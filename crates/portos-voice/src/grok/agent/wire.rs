//! Stateless Responses API. Keep the provider's output items intact for
//! replay, including opaque reasoning and server-side search results.
use super::{Config, Error, MAX_CALLS, MAX_TEXT_BYTES, Output};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{Client, StatusCode, header, redirect, retry};
use serde::{Deserialize, Serialize, de::IgnoredAny};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Duration};

const RESPONSES: &str = "https://api.grok.com/v1/responses";
const MAX_REPLY: usize = 4 * 1024 * 1024;
const MAX_REQUEST: usize = 48 * 1024 * 1024;
const MAX_IMAGE: usize = 25 * 1024 * 1024;

pub(super) struct Http {
    client: Client,
    #[cfg(test)]
    pub(super) endpoint: String,
}

impl Http {
    pub(super) fn new() -> Result<Self, Error> {
        let client = Client::builder()
            .https_only(!cfg!(test))
            .redirect(redirect::Policy::none())
            .retry(retry::never())
            .timeout(Duration::from_secs(120))
            .user_agent(concat!("PortOS/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| Error::Disconnected)?;
        Ok(Self {
            client,
            #[cfg(test)]
            endpoint: RESPONSES.into(),
        })
    }

    pub(super) async fn post(&self, key: String, request: &Request<'_>) -> Result<Vec<Value>, Error> {
        #[cfg(test)]
        let endpoint = self.endpoint.as_str();
        #[cfg(not(test))]
        let endpoint = RESPONSES;
        let body = serde_json::to_vec(request).map_err(|_| Error::InvalidInput)?;
        if body.len() > MAX_REQUEST {
            return Err(Error::InvalidInput);
        }
        let mut response = self
            .client
            .post(endpoint)
            .bearer_auth(key)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(transport)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED => return Err(Error::Rejected),
            StatusCode::PAYMENT_REQUIRED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => return Err(Error::AgentRefused),
            status if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS => return Err(Error::Disconnected),
            _ => return Err(Error::Refused),
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport)? {
            if chunk.len() > MAX_REPLY - bytes.len() {
                return Err(Error::Protocol);
            }
            bytes.extend_from_slice(&chunk);
        }
        let reply: Reply = serde_json::from_slice(&bytes).map_err(|_| Error::Protocol)?;
        if reply.status != "completed" || reply.error.is_some() {
            return Err(Error::Refused);
        }
        Ok(reply.output)
    }
}

fn transport(error: reqwest::Error) -> Error {
    if error.is_timeout() { Error::Timeout } else { Error::Disconnected }
}

#[derive(Deserialize)]
struct Reply {
    status: String,
    error: Option<IgnoredAny>,
    output: Vec<Value>,
}

pub(super) struct Call {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) arguments: Value,
}

pub(super) enum Step {
    Answer(String),
    Calls(Vec<Call>),
}

#[derive(Serialize)]
pub(super) struct Request<'a> {
    model: &'a str,
    instructions: &'a str,
    store: bool,
    include: [&'static str; 1],
    max_output_tokens: u32,
    pub(super) input: &'a mut Vec<Value>,
    #[serde(skip)]
    checkpoint: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parallel_tool_calls: Option<bool>,
    #[serde(skip)]
    output_bytes: usize,
}

// The request only appends. A single index preserves even large image
// histories on cancellation or error without making a second copy.
impl Drop for Request<'_> {
    fn drop(&mut self) {
        self.input.truncate(self.checkpoint);
    }
}

impl<'a> Request<'a> {
    pub(super) fn new(config: &'a Config, mut tools: Vec<Value>, input: &'a mut Vec<Value>) -> Result<Self, Error> {
        let mut names = HashSet::new();
        for tool in &tools {
            let name = tool["name"].as_str().filter(|name| !name.is_empty()).ok_or(Error::Settings)?;
            if tool["type"] != "function" || !names.insert(name) {
                return Err(Error::Settings);
            }
        }
        if config.web_search {
            tools.push(json!({"type":"web_search"}));
        }
        if config.x_search {
            tools.push(json!({"type":"x_search"}));
        }
        Ok(Self {
            model: &config.model,
            instructions: &config.instructions,
            store: false,
            include: ["reasoning.encrypted_content"],
            max_output_tokens: 4096,
            checkpoint: input.len(),
            input,
            tool_choice: (!tools.is_empty()).then_some("auto"),
            parallel_tool_calls: (!tools.is_empty()).then_some(false),
            tools,
            output_bytes: 0,
        })
    }

    pub(super) fn commit(&mut self) {
        self.checkpoint = self.input.len();
    }

    /// Validate the entire response before the first local side effect.
    pub(super) fn accept(&mut self, mut output: Vec<Value>, delivered: &HashSet<String>) -> Result<Step, Error> {
        let mut calls = Vec::new();
        let mut ids = HashSet::new();
        let mut text = String::new();
        for item in &mut output {
            match item["type"].as_str() {
                Some("reasoning") => {
                    // xAI rejects content:null when replaying a reasoning item.
                    if item["content"].is_null() {
                        item.as_object_mut().ok_or(Error::Protocol)?.remove("content");
                    }
                }
                Some("function_call") => {
                    let call = self.call(item)?;
                    if calls.len() >= MAX_CALLS || delivered.contains(&call.id) || !ids.insert(call.id.clone()) {
                        return Err(Error::Protocol);
                    }
                    calls.push(call);
                }
                Some("message") => {
                    if item["role"] != "assistant" || item.get("status").is_some_and(|s| s != "completed") {
                        return Err(Error::Protocol);
                    }
                    for part in item["content"].as_array().ok_or(Error::Protocol)? {
                        if part["type"] != "output_text" {
                            return Err(Error::Refused);
                        }
                        text.push_str(part["text"].as_str().ok_or(Error::Protocol)?);
                    }
                }
                // X search may also arrive as a custom_tool_call. Never
                // dispatch a server-side tool to the host.
                Some("web_search_call" | "x_search_call" | "custom_tool_call") => {}
                _ => return Err(Error::Protocol),
            }
        }
        self.input.append(&mut output);
        if !calls.is_empty() {
            Ok(Step::Calls(calls))
        } else if text.trim().is_empty() || text.len() > MAX_TEXT_BYTES {
            Err(Error::Protocol)
        } else {
            Ok(Step::Answer(text))
        }
    }

    fn call(&self, item: &Value) -> Result<Call, Error> {
        let id = item["call_id"].as_str().filter(|s| !s.trim().is_empty() && s.len() <= 256).ok_or(Error::Protocol)?;
        let name = item["name"].as_str().ok_or(Error::Protocol)?;
        if item.get("status").is_some_and(|s| s != "completed")
            || !self.tools.iter().any(|tool| tool["type"] == "function" && tool["name"] == name)
        {
            return Err(Error::Protocol);
        }
        let raw = item["arguments"].as_str().filter(|s| s.len() <= MAX_TEXT_BYTES).ok_or(Error::Protocol)?;
        let arguments: Value = serde_json::from_str(raw).map_err(|_| Error::Protocol)?;
        if !arguments.is_object() {
            return Err(Error::Protocol);
        }
        Ok(Call { id: id.to_owned(), name: name.to_owned(), arguments })
    }

    pub(super) fn result(&mut self, id: String, result: Output) -> Result<(), Error> {
        self.output_bytes += result.text.len();
        if self.output_bytes > MAX_REQUEST {
            return Err(Error::InvalidInput);
        }
        let mut item = json!({"type":"function_call_output","call_id":id});
        item["output"] = if result.images.is_empty() {
            Value::String(result.text)
        } else {
            let mut parts = vec![json!({"type":"input_text","text":result.text})];
            for image in result.images {
                self.output_bytes += image.len();
                if self.output_bytes > MAX_REQUEST || !inline_image(&image) {
                    return Err(Error::InvalidInput);
                }
                let mut part = json!({"type":"input_image"});
                part["image_url"] = Value::String(image);
                parts.push(part);
            }
            Value::Array(parts)
        };
        self.input.push(item);
        Ok(())
    }
}

fn inline_image(url: &str) -> bool {
    let Some((prefix, data)) = url.split_once(',') else { return false };
    let signature: &[u8] = match prefix {
        "data:image/png;base64" => b"\x89PNG\r\n\x1a\n",
        "data:image/jpeg;base64" => b"\xff\xd8\xff",
        _ => return false,
    };
    data.len() <= MAX_IMAGE.div_ceil(3) * 4
        && STANDARD.decode(data).is_ok_and(|bytes| bytes.len() <= MAX_IMAGE && bytes.starts_with(signature))
}
