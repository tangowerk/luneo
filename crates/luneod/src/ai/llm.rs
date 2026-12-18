//! Provider-neutral chat with tools: request bodies for OpenAI chat completions and the
//! Anthropic Messages API, and parsers for their server-sent event streams. No I/O here.

use serde_json::{Value as Json, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Api {
    OpenAi,
    Anthropic,
}

impl Api {
    pub fn parse(s: &str) -> Option<Api> {
        match s {
            "openai" => Some(Api::OpenAi),
            "anthropic" => Some(Api::Anthropic),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub schema: Json,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Parsed arguments (an object); Err: the model sent invalid JSON.
    pub args: Result<Json, String>,
}

#[derive(Clone, Debug)]
pub struct ToolResult {
    pub id: String,
    pub content: String,
    pub error: bool,
    /// Screenshots the tool returned (base64 JPEG, B-041).
    pub images: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum Msg {
    User(String),
    /// A user message with an image (base64 JPEG).
    UserImage { text: String, png: String },
    Assistant {
        text: String,
        calls: Vec<ToolCall>,
        /// Anthropic: the content blocks as received (thinking blocks must go back unchanged).
        raw: Option<Json>,
    },
    Results(Vec<ToolResult>),
}

#[derive(Clone, Debug)]
pub struct Req {
    pub api: Api,
    pub url: String,
    pub model: String,
    pub key: Option<String>,
    pub effort: Option<String>,
    pub temperature: Option<f32>,
    pub max_tokens: u32,
    pub system: String,
    pub tools: Vec<Tool>,
    pub messages: Vec<Msg>,
}

/// Anthropic API version sent in `anthropic-version`.
const ANTHROPIC_VERSION: &str = "2026-10-21";

fn join(base: &str, path: &str) -> String {
    format!("{}/{}", base.trim_end_matches('/'), path)
}

/// URL, headers and JSON body of a streaming request.
pub fn build(r: &Req) -> (String, Vec<(String, String)>, Json) {
    let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
    match r.api {
        Api::OpenAi => {
            if let Some(k) = &r.key {
                headers.push(("authorization".into(), format!("Bearer {k}")));
            }
            let mut messages = vec![json!({ "role": "system", "content": r.system })];
            for m in &r.messages {
                match m {
                    Msg::User(t) => messages.push(json!({ "role": "user", "content": t })),
                    Msg::UserImage { text, png } => messages.push(json!({ "role": "user", "content": [
                        { "type": "text", "text": text },
                        { "type": "image_url", "image_url": { "url": format!("data:image/jpeg;base64,{png}") } },
                    ] })),
                    Msg::Assistant { text, calls, .. } => {
                        let mut a = json!({ "role": "assistant", "content": if text.is_empty() { Json::Null } else { json!(text) } });
                        if !calls.is_empty() {
                            a["tool_calls"] = calls
                                .iter()
                                .map(|c| {
                                    let args = c.args.as_ref().map_or("{}".to_string(), |a| a.to_string());
                                    json!({ "id": c.id, "type": "function", "function": { "name": c.name, "arguments": args } })
                                })
                                .collect();
                        }
                        messages.push(a);
                    }
                    Msg::Results(rs) => {
                        for x in rs {
                            messages.push(json!({ "role": "tool", "tool_call_id": x.id, "content": x.content }));
                        }
                        // Tool messages carry text only: the screenshots follow as a user message.
                        let imgs: Vec<&String> = rs.iter().flat_map(|x| &x.images).collect();
                        if !imgs.is_empty() {
                            let mut parts = vec![json!({ "type": "text", "text": "The screenshots returned by the tool calls above:" })];
                            parts.extend(imgs.iter().map(|d| json!({ "type": "image_url", "image_url": { "url": format!("data:image/jpeg;base64,{d}") } })));
                            messages.push(json!({ "role": "user", "content": parts }));
                        }
                    }
                }
            }
            let tools: Vec<Json> = r
                .tools
                .iter()
                .map(|t| json!({ "type": "function", "function": { "name": t.name, "description": t.description, "parameters": t.schema } }))
                .collect();
            let mut body = json!({
                "model": r.model,
                "stream": true,
                "max_tokens": r.max_tokens,
                "messages": messages,
            });
            if !tools.is_empty() {
                body["tools"] = json!(tools);
                body["tool_choice"] = json!("auto");
                // llama.cpp answers with one call per reply unless asked for several.
                body["parallel_tool_calls"] = json!(true);
            }
            if let Some(t) = r.temperature {
                body["temperature"] = json!(t);
            }
            (join(&r.url, "chat/completions"), headers, body)
        }
        Api::Anthropic => {
            if let Some(k) = &r.key {
                headers.push(("x-api-key".into(), k.clone()));
            }
            headers.push(("anthropic-version".into(), ANTHROPIC_VERSION.into()));
            // Server-side fallback on refusals for the models that support it.
            let fallback = ["claude-opus-5", "claude-fable-5", "claude-sonnet-5-5"].iter().any(|p| r.model.starts_with(p));
            if fallback {
                headers.push(("anthropic-beta".into(), "server-side-fallback-2026-07-01".into()));
            }
            let mut messages: Vec<Json> = Vec::new();
            let mut push = |role: &str, blocks: Vec<Json>| {
                // Consecutive messages of one role merge (tool results + the next question).
                if let Some(last) = messages.last_mut()
                    && last["role"] == role
                    && let Some(c) = last["content"].as_array_mut()
                {
                    c.extend(blocks);
                    return;
                }
                messages.push(json!({ "role": role, "content": blocks }));
            };
            for m in &r.messages {
                match m {
                    Msg::User(t) => push("user", vec![json!({ "type": "text", "text": t })]),
                    Msg::UserImage { text, png } => push("user", vec![
                        json!({ "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": png } }),
                        json!({ "type": "text", "text": text }),
                    ]),
                    Msg::Assistant { text, calls, raw } => {
                        let blocks = match raw.as_ref().and_then(|r| r.as_array()) {
                            Some(b) => b.clone(),
                            None => {
                                let mut b = Vec::new();
                                if !text.is_empty() {
                                    b.push(json!({ "type": "text", "text": text }));
                                }
                                for c in calls {
                                    b.push(json!({ "type": "tool_use", "id": c.id, "name": c.name, "input": c.args.clone().unwrap_or(json!({})) }));
                                }
                                b
                            }
                        };
                        push("assistant", blocks);
                    }
                    Msg::Results(rs) => push(
                        "user",
                        rs.iter()
                            .map(|x| {
                                // A tool result may hold image blocks next to its text (B-041).
                                let content = if x.images.is_empty() {
                                    json!(x.content)
                                } else {
                                    let mut c = vec![json!({ "type": "text", "text": x.content })];
                                    c.extend(x.images.iter().map(|d| {
                                        json!({ "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": d } })
                                    }));
                                    json!(c)
                                };
                                json!({ "type": "tool_result", "tool_use_id": x.id, "content": content, "is_error": x.error })
                            })
                            .collect(),
                    ),
                }
            }
            // Second breakpoint on the newest block: each step of a tool loop reads the conversation so
            // far from the cache instead of paying for it again (the first one covers tools + system).
            if let Some(block) = messages
                .last_mut()
                .and_then(|m| m["content"].as_array_mut())
                .and_then(|c| c.last_mut())
                .and_then(Json::as_object_mut)
            {
                block.insert("cache_control".into(), json!({ "type": "ephemeral" }));
            }
            let tools: Vec<Json> =
                r.tools.iter().map(|t| json!({ "name": t.name, "description": t.description, "input_schema": t.schema })).collect();
            let mut body = json!({
                "model": r.model,
                "max_tokens": r.max_tokens,
                "stream": true,
                // The breakpoint on the system prompt caches tools + system.
                "system": [{ "type": "text", "text": r.system, "cache_control": { "type": "ephemeral" } }],
                "messages": messages,
            });
            if !tools.is_empty() {
                body["tools"] = json!(tools);
            }
            if let Some(e) = &r.effort {
                body["output_config"] = json!({ "effort": e });
            }
            if fallback {
                body["fallbacks"] = json!("default");
            }
            (join(&r.url, "v1/messages"), headers, body)
        }
    }
}

/// Error message of a non-2xx reply body (both APIs nest it in `error.message`).
pub fn error_message(status: u16, body: &str) -> String {
    let msg = serde_json::from_str::<Json>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().or(v["error"].as_str()).or(v["message"].as_str()).map(str::to_string))
        .unwrap_or_else(|| body.chars().take(200).collect::<String>().trim().to_string());
    format!("HTTP {status}: {msg}")
}

/// One model reply, assembled from the stream.
#[derive(Clone, Debug, Default)]
pub struct Turn {
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub raw: Option<Json>,
    pub stop: Option<String>,
}

#[derive(Default)]
struct Partial {
    id: String,
    name: String,
    args: String,
}

/// Incremental parser of a reply stream (`data:` lines).
pub struct Stream {
    api: Api,
    text: String,
    /// OpenAI: tool calls by index.
    calls: Vec<Partial>,
    /// Anthropic: content blocks by index; tool inputs collect in `partial_json` first.
    blocks: Vec<Json>,
    stop: Option<String>,
    error: Option<String>,
    done: bool,
}

impl Stream {
    pub fn new(api: Api) -> Stream {
        Stream { api, text: String::new(), calls: Vec::new(), blocks: Vec::new(), stop: None, error: None, done: false }
    }

    /// Feeds one line; returns new answer text, if any.
    pub fn line(&mut self, line: &str) -> Option<String> {
        let data = line.strip_prefix("data:")?.trim();
        if data == "[DONE]" {
            self.done = true;
            return None;
        }
        let v: Json = serde_json::from_str(data).ok()?;
        match self.api {
            Api::OpenAi => self.openai(&v),
            Api::Anthropic => self.anthropic(&v),
        }
    }

    fn openai(&mut self, v: &Json) -> Option<String> {
        if let Some(e) = v.get("error") {
            self.error = Some(e["message"].as_str().map_or_else(|| e.to_string(), str::to_string));
            return None;
        }
        let ch = &v["choices"][0];
        if let Some(r) = ch["finish_reason"].as_str() {
            self.stop = Some(r.to_string());
        }
        let d = &ch["delta"];
        if let Some(tcs) = d["tool_calls"].as_array() {
            for (n, tc) in tcs.iter().enumerate() {
                let i = tc["index"].as_u64().map_or(n, |i| i as usize);
                while self.calls.len() <= i {
                    self.calls.push(Partial::default());
                }
                let p = &mut self.calls[i];
                if let Some(id) = tc["id"].as_str() {
                    p.id = id.to_string();
                }
                if let Some(name) = tc["function"]["name"].as_str() {
                    p.name.push_str(name);
                }
                if let Some(a) = tc["function"]["arguments"].as_str() {
                    p.args.push_str(a);
                }
            }
        }
        let t = d["content"].as_str().filter(|t| !t.is_empty())?;
        self.text.push_str(t);
        Some(t.to_string())
    }

    fn anthropic(&mut self, v: &Json) -> Option<String> {
        let i = v["index"].as_u64().unwrap_or(0) as usize;
        match v["type"].as_str()? {
            "content_block_start" => {
                while self.blocks.len() <= i {
                    self.blocks.push(Json::Null);
                }
                self.blocks[i] = v["content_block"].clone();
                None
            }
            "content_block_delta" => {
                let d = &v["delta"];
                let b = self.blocks.get_mut(i)?;
                match d["type"].as_str()? {
                    "text_delta" => {
                        let t = d["text"].as_str()?;
                        let cur = b["text"].as_str().unwrap_or("").to_string();
                        b["text"] = json!(cur + t);
                        self.text.push_str(t);
                        Some(t.to_string())
                    }
                    "input_json_delta" => {
                        let cur = b["partial_json"].as_str().unwrap_or("").to_string();
                        b["partial_json"] = json!(cur + d["partial_json"].as_str().unwrap_or(""));
                        None
                    }
                    "thinking_delta" => {
                        let cur = b["thinking"].as_str().unwrap_or("").to_string();
                        b["thinking"] = json!(cur + d["thinking"].as_str().unwrap_or(""));
                        None
                    }
                    "signature_delta" => {
                        let cur = b["signature"].as_str().unwrap_or("").to_string();
                        b["signature"] = json!(cur + d["signature"].as_str().unwrap_or(""));
                        None
                    }
                    _ => None,
                }
            }
            "message_delta" => {
                if let Some(r) = v["delta"]["stop_reason"].as_str() {
                    self.stop = Some(r.to_string());
                }
                None
            }
            "message_stop" => {
                self.done = true;
                None
            }
            "error" => {
                self.error = Some(v["error"]["message"].as_str().unwrap_or("stream error").to_string());
                None
            }
            _ => None,
        }
    }

    /// The assembled reply.
    pub fn finish(self) -> Result<Turn, String> {
        if let Some(e) = self.error {
            return Err(e);
        }
        let parse = |s: &str| -> Result<Json, String> {
            if s.trim().is_empty() {
                return Ok(json!({}));
            }
            serde_json::from_str::<Json>(s).map_err(|e| format!("invalid tool arguments: {e}")).and_then(|v| {
                if v.is_object() { Ok(v) } else { Err("tool arguments are not an object".into()) }
            })
        };
        match self.api {
            Api::OpenAi => {
                let calls = self
                    .calls
                    .into_iter()
                    .enumerate()
                    .filter(|(_, p)| !p.name.is_empty())
                    .map(|(n, p)| ToolCall { id: if p.id.is_empty() { format!("call_{n}") } else { p.id }, name: p.name, args: parse(&p.args) })
                    .collect();
                Ok(Turn { text: self.text, calls, raw: None, stop: self.stop })
            }
            Api::Anthropic => {
                let mut calls = Vec::new();
                let mut blocks = Vec::new();
                for mut b in self.blocks.into_iter().filter(|b| !b.is_null()) {
                    if b["type"] == "tool_use" {
                        let args = match b.get("partial_json").and_then(Json::as_str) {
                            Some(s) => parse(s),
                            None => Ok(b["input"].clone()),
                        };
                        if let Some(o) = b.as_object_mut() {
                            o.remove("partial_json");
                        }
                        b["input"] = args.clone().unwrap_or(json!({}));
                        calls.push(ToolCall {
                            id: b["id"].as_str().unwrap_or_default().to_string(),
                            name: b["name"].as_str().unwrap_or_default().to_string(),
                            args,
                        });
                    }
                    blocks.push(b);
                }
                if self.stop.as_deref() == Some("refusal") && self.text.is_empty() {
                    return Err("the model declined this request".into());
                }
                Ok(Turn { text: self.text, calls, raw: Some(Json::Array(blocks)), stop: self.stop })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(api: Api) -> Req {
        Req {
            api,
            url: "http://x/v1/".into(),
            model: "m".into(),
            key: Some("k".into()),
            effort: Some("low".into()),
            temperature: None,
            max_tokens: 100,
            system: "sys".into(),
            tools: vec![Tool { name: "audio_volume".into(), description: "d".into(), schema: json!({ "type": "object" }) }],
            messages: vec![
                Msg::User("leiser".into()),
                Msg::Assistant {
                    text: String::new(),
                    calls: vec![ToolCall { id: "c1".into(), name: "audio_volume".into(), args: Ok(json!({ "delta": -10 })) }],
                    raw: None,
                },
                Msg::Results(vec![ToolResult { id: "c1".into(), content: "volume 50 → 40".into(), error: false, images: Vec::new() }]),
                Msg::User("danke".into()),
            ],
        }
    }

    #[test]
    fn openai_body() {
        let (url, h, b) = build(&req(Api::OpenAi));
        assert_eq!(url, "http://x/v1/chat/completions");
        assert!(h.contains(&("authorization".into(), "Bearer k".into())));
        let m = b["messages"].as_array().unwrap();
        assert_eq!(m[0]["role"], "system");
        assert_eq!(m[2]["tool_calls"][0]["function"]["arguments"], "{\"delta\":-10}");
        assert_eq!(m[3]["role"], "tool");
        assert_eq!(m[4]["content"], "danke");
        assert_eq!(b["tools"][0]["function"]["name"], "audio_volume");
    }

    fn with_image(api: Api) -> Json {
        let mut r = req(api);
        r.messages[2] = Msg::Results(vec![ToolResult {
            id: "c1".into(),
            content: "monitor DP-2".into(),
            error: false,
            images: vec!["AAAA".into()],
        }]);
        build(&r).2
    }

    #[test]
    fn tool_result_images() {
        // Anthropic: image blocks inside the tool_result.
        let b = with_image(Api::Anthropic);
        let c = &b["messages"][2]["content"][0]["content"];
        assert_eq!(c[0], json!({ "type": "text", "text": "monitor DP-2" }));
        assert_eq!(c[1]["type"], "image");
        assert_eq!(c[1]["source"], json!({ "type": "base64", "media_type": "image/jpeg", "data": "AAAA" }));
        // OpenAI: the tool message stays text, the picture follows as a user message.
        let b = with_image(Api::OpenAi);
        let m = b["messages"].as_array().unwrap();
        assert_eq!(m[3]["role"], "tool");
        assert_eq!(m[3]["content"], "monitor DP-2");
        assert_eq!(m[4]["role"], "user");
        assert_eq!(m[4]["content"][1]["image_url"]["url"], "data:image/jpeg;base64,AAAA");
        assert_eq!(m[5]["content"], "danke");
    }

    #[test]
    fn anthropic_body_merges_results_and_question() {
        let (url, h, b) = build(&req(Api::Anthropic));
        assert_eq!(url, "http://x/v1/v1/messages");
        assert!(h.iter().any(|(k, v)| k == "anthropic-version" && v == ANTHROPIC_VERSION));
        let m = b["messages"].as_array().unwrap();
        assert_eq!(m.len(), 3);
        assert_eq!(m[1]["content"][0]["type"], "tool_use");
        assert_eq!(m[2]["content"][0]["type"], "tool_result");
        assert_eq!(m[2]["content"][1]["text"], "danke");
        // The newest block is the second cache breakpoint; nothing else in the messages carries one.
        assert_eq!(m[2]["content"][1]["cache_control"]["type"], "ephemeral");
        assert_eq!(b["messages"].to_string().matches("cache_control").count(), 1);
        assert_eq!(b["output_config"]["effort"], "low");
    }

    #[test]
    fn openai_stream() {
        let mut s = Stream::new(Api::OpenAi);
        let lines = [
            r#"data: {"choices":[{"delta":{"content":"Ok"}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"audio_volume","arguments":"{\"del"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"ta\":-5}"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            "data: [DONE]",
        ];
        let text: String = lines.iter().filter_map(|l| s.line(l)).collect();
        assert_eq!(text, "Ok");
        let t = s.finish().unwrap();
        assert_eq!(t.calls[0].args, Ok(json!({ "delta": -5 })));
        assert_eq!(t.stop.as_deref(), Some("tool_calls"));
    }

    #[test]
    fn anthropic_stream_keeps_thinking() {
        let mut s = Stream::new(Api::Anthropic);
        for l in [
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}"#,
            r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
            r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Mach ich."}}"#,
            r#"data: {"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"t1","name":"audio_mute","input":{}}}"#,
            r#"data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"mute\":"}}"#,
            r#"data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"true}"}}"#,
            r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#,
            r#"data: {"type":"message_stop"}"#,
        ] {
            s.line(l);
        }
        let t = s.finish().unwrap();
        assert_eq!(t.text, "Mach ich.");
        assert_eq!(t.calls[0].args, Ok(json!({ "mute": true })));
        let raw = t.raw.unwrap();
        assert_eq!(raw[0]["signature"], "sig");
        assert_eq!(raw[2]["input"]["mute"], true);
        assert!(raw[2].get("partial_json").is_none());
    }

    #[test]
    fn errors() {
        let mut s = Stream::new(Api::Anthropic);
        s.line(r#"data: {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#);
        assert_eq!(s.finish().unwrap_err(), "Overloaded");
        assert_eq!(error_message(401, r#"{"error":{"message":"bad key"}}"#), "HTTP 401: bad key");
    }
}
