use super::settings::{AiSettings, ProviderKind, ProviderSettings};
use anthropic::{
    CallError,
    types::messages::{
        Base64ImageSourceMediaType, ContentBlockParam, EffortLevel, ImageBlockParam,
        JsonOutputFormat, MessageCreateParams, MessageParam, OutputConfig, StopReason,
    },
};
use base64::{Engine, prelude::BASE64_STANDARD};
use reqwest::{
    StatusCode,
    blocking::{Client, RequestBuilder},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::runtime::Runtime;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(90);

/// What's needed to send requests. Anthropic's crate is async, so it needs a runtime.
pub struct Clients {
    http: Client,
    runtime: Runtime,
}

impl Clients {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            http: Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .build()
                .map_err(|e| e.to_string())?,
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct AgentReply {
    /// False if what the user asked for isn't visible
    pub found: bool,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub message: String,
}

#[derive(Debug)]
pub struct ProviderErr {
    pub message: String,
    /// Sending the same request again will fail the same way, like with a wrong API key.
    pub is_permanent: bool,
}

impl ProviderErr {
    fn permanent(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_permanent: true,
        }
    }

    fn temporary(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_permanent: false,
        }
    }
}

fn reply_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "found": {"type": "boolean"},
            "x": {"type": "integer"},
            "y": {"type": "integer"},
            "width": {"type": "integer"},
            "height": {"type": "integer"},
            "message": {"type": "string"},
        },
        "required": ["found", "x", "y", "width", "height", "message"],
        "additionalProperties": false,
    })
}

/// Sends the picture with the prompts, and waits for the area selected by the model.
pub fn ask(
    clients: &Clients,
    settings: &AiSettings,
    system: &str,
    prompt: &str,
    jpeg: &[u8],
) -> Result<AgentReply, ProviderErr> {
    let active = settings.active();
    let key = settings.api_key();

    if active.model.trim().is_empty() {
        return Err(ProviderErr::permanent(
            "No model is set. Add one to AiAgent in the settings.",
        ));
    }

    if key.is_none() && settings.provider != ProviderKind::OpenAiCompatible {
        return Err(ProviderErr::permanent(format!(
            "No API key is set for {:?}. Add one to AiAgent in the settings.",
            settings.provider
        )));
    }

    if settings.provider == ProviderKind::Claude {
        return ask_claude(
            &clients.runtime,
            key.unwrap_or_default(),
            active,
            system,
            prompt,
            jpeg,
        );
    }

    let base_url = active.base_url.trim().trim_end_matches('/');

    let mut request = clients.http.post(format!("{base_url}/chat/completions"));

    if let Some(key) = key {
        request = request.bearer_auth(key);
    }

    let image = BASE64_STANDARD.encode(jpeg);
    let body = open_ai_body(active.model.trim(), system, prompt, &image);

    parse_reply(open_ai_text(&send(request, &body)?)?)
}

/// Timeouts (408), conflicts (409), and rate limits (429) can succeed later.
fn is_permanent_status(status: StatusCode) -> bool {
    status.is_client_error() && ![408, 409, 429].contains(&status.as_u16())
}

fn send(request: RequestBuilder, body: &Value) -> Result<Value, ProviderErr> {
    let response = request
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .map_err(|e| match e.is_builder() {
            true => ProviderErr::permanent(format!("The request is invalid: {e}")),
            false => ProviderErr::temporary(format!("The request failed: {e}")),
        })?;

    let status = response.status();

    let text = response
        .text()
        .map_err(|e| ProviderErr::temporary(format!("The response failed: {e}")))?;

    let parsed = serde_json::from_str::<Value>(&text);

    if !status.is_success() {
        let detail: String = parsed
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(|v| v.to_string()))
            .unwrap_or(text)
            .chars()
            .take(300)
            .collect();

        return Err(ProviderErr {
            message: format!("{status}: {detail}"),
            is_permanent: is_permanent_status(status),
        });
    }

    parsed.map_err(|e| ProviderErr::temporary(format!("The response isn't JSON: {e}")))
}

fn open_ai_body(model: &str, system: &str, prompt: &str, image: &str) -> Value {
    json!({
        "model": model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": [
                {"type": "text", "text": prompt},
                {"type": "image_url", "image_url": {
                    "url": format!("data:image/jpeg;base64,{image}"),
                    "detail": "high",
                }},
            ]},
        ],
        "response_format": {
            "type": "json_schema",
            "json_schema": {"name": "crop", "strict": true, "schema": reply_schema()},
        },
    })
}

fn open_ai_text(response: &Value) -> Result<&str, ProviderErr> {
    let message = &response["choices"][0]["message"];

    if let Some(refusal) = message["refusal"].as_str() {
        return Err(ProviderErr::temporary(format!("Refused: {refusal}")));
    }

    message["content"]
        .as_str()
        .ok_or_else(|| ProviderErr::temporary("The response is empty."))
}

fn ask_claude(
    runtime: &Runtime,
    key: String,
    settings: &ProviderSettings,
    system: &str,
    prompt: &str,
    jpeg: &[u8],
) -> Result<AgentReply, ProviderErr> {
    // The agent already tries again on its interval, so the crate doesn't need to.
    let client = anthropic::Client::builder()
        .api_key(key)
        .base_url(settings.base_url.trim())
        .timeout(REQUEST_TIMEOUT)
        .max_retries(0)
        .build()
        .map_err(|e| ProviderErr::permanent(format!("The Claude settings are invalid: {e}")))?;

    let image = ImageBlockParam::from_bytes(jpeg.to_vec(), Base64ImageSourceMediaType::Jpeg);

    let params = MessageCreateParams::new(
        settings.model.trim(),
        [MessageParam::user([
            image.into(),
            ContentBlockParam::text(prompt),
        ])],
        16000,
    )
    .system(system)
    .output_config(
        OutputConfig::new()
            .effort(EffortLevel::Low)
            .format(JsonOutputFormat::new(reply_schema())),
    );

    let message = runtime
        .block_on(async { client.messages().create(params).await })
        .map_err(|e| ProviderErr {
            is_permanent: match &e {
                CallError::Api(e) => is_permanent_status(e.status()),
                CallError::Request(_) => true,
                _ => false,
            },
            message: e.to_string(),
        })?;

    match message.stop_reason {
        Some(StopReason::EndTurn) => parse_reply(&message.text()),
        other => Err(ProviderErr::temporary(format!(
            "The response is incomplete: {other:?}."
        ))),
    }
}

/// Not every compatible server enforces the schema, so text around the JSON is ignored.
fn parse_reply(text: &str) -> Result<AgentReply, ProviderErr> {
    let json = match (text.find('{'), text.rfind('}')) {
        (Some(start), Some(end)) if start < end => &text[start..=end],
        _ => text,
    };

    serde_json::from_str(json)
        .map_err(|e| ProviderErr::temporary(format!("The model didn't return a crop: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread::JoinHandle,
    };

    const REPLY: &str =
        r#"{"found":true,"x":10,"y":20,"width":300,"height":200,"message":"Following."}"#;

    /// Responds to a single request, and returns what was received.
    fn serve(status: &'static str, body: String) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/", listener.local_addr().unwrap());

        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut data = vec![];
            let mut buf = [0u8; 4096];

            loop {
                let n = stream.read(&mut buf).unwrap();
                data.extend_from_slice(&buf[..n]);

                let text = String::from_utf8_lossy(&data).to_string();

                if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                    let len: usize = head
                        .lines()
                        .find_map(|v| {
                            v.to_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap())
                        })
                        .unwrap();

                    if rest.len() >= len {
                        write!(
                            stream,
                            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .unwrap();

                        return text;
                    }
                }
            }
        });

        (url, handle)
    }

    fn settings(provider: ProviderKind, url: &str) -> AiSettings {
        let mut settings = AiSettings::default();

        settings.provider = provider;

        let active = settings.active_mut();
        active.api_key = " secret ".into();
        active.model = "test-model".into();
        active.base_url = url.into();

        settings
    }

    fn request_json(request: &str) -> Value {
        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
    }

    #[test]
    fn chat_gpt_round_trip() {
        let body = json!({"choices": [{"message": {"content": REPLY, "refusal": null}}]});
        let (url, server) = serve("200 OK", body.to_string());

        let reply = ask(
            &Clients::new().unwrap(),
            &settings(ProviderKind::ChatGpt, &url),
            "system",
            "prompt",
            b"jpeg",
        )
        .unwrap();

        assert!(reply.found);
        assert_eq!((reply.x, reply.width), (10.0, 300.0));

        let request = server.join().unwrap();
        assert!(request.starts_with("POST /v1/chat/completions "));
        assert!(request.contains("authorization: Bearer secret\r\n"));

        let sent = request_json(&request);
        assert_eq!(sent["model"], "test-model");
        assert_eq!(
            sent["messages"][1]["content"][1]["image_url"]["url"],
            "data:image/jpeg;base64,anBlZw=="
        );
    }

    #[test]
    fn claude_round_trip() {
        let body = json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": "test-model",
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "content": [
                {"type": "thinking", "thinking": "", "signature": "abc"},
                {"type": "text", "text": REPLY},
            ],
            "usage": {"input_tokens": 1, "output_tokens": 1},
        });
        let (url, server) = serve("200 OK", body.to_string());

        let reply = ask(
            &Clients::new().unwrap(),
            &settings(ProviderKind::Claude, url.trim_end_matches("/v1/")),
            "system",
            "prompt",
            b"jpeg",
        )
        .unwrap();

        assert_eq!(reply.message, "Following.");

        let request = server.join().unwrap();
        assert!(request.starts_with("POST /v1/messages "));
        assert!(request.contains("secret\r\n"));

        let sent = request_json(&request);
        assert_eq!(
            sent["messages"][0]["content"][0]["source"]["data"],
            "anBlZw=="
        );
        assert_eq!(sent["output_config"]["format"]["schema"], reply_schema());
    }

    #[test]
    fn http_errors_are_reported() {
        for (provider, status, is_permanent) in [
            (ProviderKind::ChatGpt, "401 Unauthorized", true),
            (ProviderKind::ChatGpt, "429 Too Many Requests", false),
            (ProviderKind::ChatGpt, "500 Internal Server Error", false),
            (ProviderKind::Claude, "401 Unauthorized", true),
            (ProviderKind::Claude, "429 Too Many Requests", false),
        ] {
            let (url, server) = serve(
                status,
                r#"{"type":"error","error":{"type":"some_error","message":"details"}}"#.into(),
            );

            let err = ask(
                &Clients::new().unwrap(),
                &settings(provider, &url),
                "",
                "",
                b"",
            )
            .unwrap_err();

            server.join().unwrap();

            assert_eq!(err.is_permanent, is_permanent, "{status}");
            assert!(err.message.contains("details"));
        }
    }

    #[test]
    fn incomplete_responses_are_errors() {
        assert!(open_ai_text(&json!({"choices": [{"message": {"refusal": "no"}}]})).is_err());
        assert!(open_ai_text(&json!({})).is_err());
        assert!(parse_reply("I can't do that").is_err());
        assert!(parse_reply(&format!("```json\n{REPLY}\n```")).is_ok());
    }
}
