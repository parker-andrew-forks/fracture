use crate::{
    ai::{
        agent::{self, Author, ChatMessage},
        settings::{
            MAX_INTERVAL_SECS, MIN_INTERVAL_SECS, ProviderKind, ai_settings, update_ai_settings,
        },
    },
    application_channel_creator::UiChannelSide,
    ui_state::UiState,
};
use gtk4::{
    self as gtk, ApplicationWindow,
    gio::ApplicationFlags,
    glib::{self, ControlFlow},
    prelude::*,
};
use std::{cell::RefCell, rc::Rc, time::Duration};

fn column() -> gtk::Box {
    gtk::Box::builder()
        .spacing(10)
        .orientation(gtk::Orientation::Vertical)
        .build()
}

fn row() -> gtk::Box {
    gtk::Box::builder()
        .spacing(10)
        .orientation(gtk::Orientation::Horizontal)
        .build()
}

fn labeled_row(label: &str, widget: &impl IsA<gtk::Widget>) -> gtk::Box {
    let row = row();

    row.append(
        &gtk::Label::builder()
            .label(label)
            .width_chars(14)
            .xalign(0.0)
            .build(),
    );

    widget.set_hexpand(true);
    row.append(widget);

    row
}

/// The part of the settings UI for the AI agent. These aren't a part of the UiState because it's
/// exported with profiles, and an API key shouldn't be.
pub fn ai_settings_display(v: &Rc<RefCell<UiState>>) -> gtk::Box {
    let settings = ai_settings();
    let base = column();
    let providers = row();

    for provider in ProviderKind::ALL {
        let btn = gtk::ToggleButton::with_label(&format!("{provider:?}"));

        btn.set_active(settings.provider == provider);

        let v2 = v.clone();

        btn.connect_clicked(move |_| {
            update_ai_settings(|v| v.provider = provider);

            // The fields need to be rebuilt for the selected provider
            v2.borrow_mut().update();
        });

        providers.append(&btn);
    }

    base.append(&providers);

    let fields = column();
    fields.add_css_class("border");

    let active = settings.active();

    let model = gtk::Entry::builder().text(&active.model).build();

    model.connect_changed(|v| {
        let text = v.text().to_string();
        update_ai_settings(|v| v.active_mut().model = text);
    });

    fields.append(&labeled_row("model", &model));

    let api_key = gtk::PasswordEntry::builder().show_peek_icon(true).build();
    api_key.set_text(&active.api_key);

    if let Some(env) = settings.provider.api_key_env() {
        api_key.set_placeholder_text(Some(&format!("Uses {env} if it's empty")));
    }

    api_key.connect_changed(|v| {
        let text = v.text().to_string();
        update_ai_settings(|v| v.active_mut().api_key = text);
    });

    fields.append(&labeled_row("api_key", &api_key));

    if settings.provider == ProviderKind::OpenAiCompatible {
        let base_url = gtk::Entry::builder().text(&active.base_url).build();

        base_url.connect_changed(|v| {
            let text = v.text().to_string();
            update_ai_settings(|v| v.active_mut().base_url = text);
        });

        fields.append(&labeled_row("base_url", &base_url));
    }

    let interval =
        gtk::SpinButton::with_range(MIN_INTERVAL_SECS as f64, MAX_INTERVAL_SECS as f64, 1.0);

    interval.set_value(settings.interval_secs as f64);

    interval.connect_value_changed(|v| {
        let secs = v.value_as_int() as u32;
        update_ai_settings(|v| v.interval_secs = secs);
    });

    fields.append(&labeled_row("interval (sec)", &interval));
    base.append(&fields);

    base
}

fn message_label(message: &ChatMessage) -> gtk::Label {
    let author = match message.author {
        Author::User => "You",
        Author::Agent => "AI",
    };

    gtk::Label::builder()
        .label(format!("{author}: {}", message.text))
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .selectable(true)
        // Selectable labels take the focus from the entry when the window opens
        .can_focus(false)
        .xalign(0.0)
        .build()
}

/// The window for sending messages to the agent. The mirror can't be used for typing because it
/// doesn't render text.
pub fn run_chat_app(channel: &Rc<RefCell<UiChannelSide>>) {
    let application = gtk::Application::builder()
        .flags(ApplicationFlags::NON_UNIQUE)
        .application_id("com.example.FirstGtkApp")
        .build();

    let channel = channel.clone();

    application.connect_activate(move |app| {
        let window = ApplicationWindow::builder()
            .application(app)
            .title("AI")
            .default_width(420)
            .default_height(380)
            .build();

        let settings = ai_settings();

        let about = gtk::Label::builder()
            .label(format!(
                "Describe what to keep in view. While it's active, a picture of the entire \
                recorded window is sent to {:?} ({}) every {} seconds.",
                settings.provider,
                settings.active().model,
                settings.interval_secs
            ))
            .wrap(true)
            .xalign(0.0)
            .build();

        let messages = column();

        let scroll = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&messages)
            .build();

        let status = gtk::Label::builder().wrap(true).xalign(0.0).build();

        let entry = gtk::Entry::builder()
            .placeholder_text("Keep the crop focused on the streamer")
            .hexpand(true)
            .build();

        let send = gtk::Button::with_label("Send");
        let stop = gtk::Button::with_label("Stop");

        entry.connect_activate(|entry| {
            agent::send_message(&entry.text());
            entry.set_text("");
        });

        let entry2 = entry.clone();

        send.connect_clicked(move |_| {
            entry2.emit_activate();
        });

        stop.connect_clicked(|_| agent::stop("Stopped."));

        let input = row();
        input.append(&entry);
        input.append(&send);
        input.append(&stop);

        let base = column();
        base.set_margin_start(10);
        base.set_margin_end(10);
        base.set_margin_top(10);
        base.set_margin_bottom(10);
        base.append(&about);
        base.append(&scroll);
        base.append(&status);
        base.append(&input);

        window.set_child(Some(&base));

        // The window is only closed from the loop below, the same as the settings UI. The channels
        // have to be dropped by the loop before the application finishes.
        let close_requested = Rc::new(RefCell::new(false));
        let loop_is_done = Rc::new(RefCell::new(false));

        {
            let close_requested = close_requested.clone();
            let loop_is_done = loop_is_done.clone();

            window.connect_close_request(move |_| {
                *close_requested.borrow_mut() = true;

                match *loop_is_done.borrow() {
                    true => glib::Propagation::Proceed,
                    false => glib::Propagation::Stop,
                }
            });
        }

        let channel = channel.clone();
        let glib_window = window.clone();
        let mut displayed = 0;

        glib::timeout_add_local(Duration::from_millis(100), move || {
            let mut should_close = *close_requested.borrow();

            while let Ok(_) = channel.borrow().kill_with_confirm_recv.try_recv() {
                should_close = true;
            }

            if should_close {
                *loop_is_done.borrow_mut() = true;
                glib_window.close();

                return ControlFlow::Break;
            }

            let (new_messages, status_text, active) = agent::with_session(|v| {
                (v.messages[displayed..].to_vec(), v.status.clone(), v.active)
            });

            if !new_messages.is_empty() {
                displayed += new_messages.len();

                for message in &new_messages {
                    messages.append(&message_label(message));
                }

                // The new labels don't have a size until the next layout
                let adjustment = scroll.vadjustment();

                glib::timeout_add_local_once(Duration::from_millis(50), move || {
                    adjustment.set_value(adjustment.upper());
                });
            }

            status.set_label(&status_text);
            stop.set_sensitive(active);

            ControlFlow::Continue
        });

        entry.grab_focus();
        window.present();
    });

    application.run();
    application.quit();
}
