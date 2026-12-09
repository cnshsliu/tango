//! The wire: JSON-RPC 2.0 envelopes and the ACP values this adapter reads or writes.
//!
//! The types here are hand-written, field for field after the protocol's own schema
//! (`agent-client-protocol-schema` 1, protocol v1). That crate is a test-only dependency: its
//! types read every line this crate emits back (see `tests/schema.rs`), so a field name or
//! shape that drifts from the schema fails the suite while the shipped binary stays free of it.
//!
//! Only what the adapter needs is modelled. A field this crate does not know is ignored when
//! reading (serde's default) and simply not written, which the schema allows for every optional
//! field; `_meta` is carried through where the protocol invites it.
use serde::Deserialize;
use serde_json::{Value, json};

/// One JSON-RPC message as it comes in: a request, a notification, or a response to ours.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Response {
        id: Value,
        outcome: Result<Value, (i64, String)>,
    },
}

/// Parse one line of JSON-RPC. `None` is a line that is not JSON-RPC at all (the caller reports
/// it as a parse error, or ignores it when there is no id to answer).
pub fn parse(line: &str) -> Option<Incoming> {
    let v: Value = serde_json::from_str(line).ok()?;
    let obj = v.as_object()?;
    let id = obj.get("id").cloned();
    if let Some(method) = obj.get("method").and_then(Value::as_str) {
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        return match id {
            Some(id) => Some(Incoming::Request {
                id,
                method: method.to_string(),
                params,
            }),
            None => Some(Incoming::Notification {
                method: method.to_string(),
                params,
            }),
        };
    }
    let id = id?;
    let outcome = match obj.get("error") {
        Some(e) => Err((
            e.get("code").and_then(Value::as_i64).unwrap_or(-32603),
            e.get("message").and_then(Value::as_str).unwrap_or("error").to_string(),
        )),
        None => Ok(obj.get("result").cloned().unwrap_or(Value::Null)),
    };
    Some(Incoming::Response { id, outcome })
}

/// A successful response line.
pub fn result(id: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

/// An error response line.
pub fn error(id: &Value, code: i64, message: impl Into<String>) -> String {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message.into()}})
        .to_string()
}

/// A request line this adapter sends. The id is a string in tango's namespace (`tango-1`), so
/// it can never collide with an id the client chose for its own requests.
pub fn request(id: &str, method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

/// A notification line this adapter sends.
pub fn notification(method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string()
}

/// The JSON-RPC codes the protocol names (`ErrorCode` in the schema).
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;

/// One ACP prompt content block, as the client sends it. Unknown block types are dropped by
/// [`Prompt::read`] rather than failing the whole prompt.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
    ResourceLink {
        uri: String,
        name: Option<String>,
    },
    Resource {
        resource: EmbeddedResource,
    },
    /// `audio` and anything a newer client invents: not a prompt tango can take.
    #[serde(other)]
    Unsupported,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EmbeddedResource {
    TextResourceContents { text: String, uri: String },
    BlobResourceContents { uri: String },
    #[serde(other)]
    Other,
}

/// What a `session/prompt` asks for, in tango's terms: the text and the image paths.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Prompt {
    pub text: String,
    /// absolute paths of images to send with the prompt (the files the adapter wrote)
    pub images: Vec<String>,
    /// blocks the protocol carried that tango cannot take (audio, an unknown type)
    pub dropped: Vec<&'static str>,
}

impl Prompt {
    /// Read the blocks. `save_image` writes one image and returns its path: the adapter owns the
    /// filesystem, the reading stays pure.
    pub fn read(blocks: Value, mut save_image: impl FnMut(&str, &str) -> Option<String>) -> Prompt {
        let mut p = Prompt::default();
        let blocks = match blocks.as_array() {
            Some(b) => b.clone(),
            None => Vec::new(),
        };
        let mut parts: Vec<String> = Vec::new();
        for b in blocks {
            let Ok(block) = serde_json::from_value::<ContentBlock>(b) else {
                p.dropped.push("malformed");
                continue;
            };
            match block {
                ContentBlock::Text { text } => parts.push(text),
                ContentBlock::Image { data, mime_type } => match save_image(&data, &mime_type) {
                    Some(path) => p.images.push(path),
                    None => p.dropped.push("image"),
                },
                // a resource link names a file the agent may read: an @ mention is how a tango
                // prompt refers to one
                ContentBlock::ResourceLink { uri, .. } => {
                    let path = uri.strip_prefix("file://").unwrap_or(&uri);
                    parts.push(format!("@{path}"));
                }
                ContentBlock::Resource { resource } => match resource {
                    EmbeddedResource::TextResourceContents { text, uri } => {
                        let path = uri.strip_prefix("file://").unwrap_or(&uri).to_string();
                        parts.push(format!("{path}:\n{text}"));
                    }
                    EmbeddedResource::BlobResourceContents { uri } => {
                        parts.push(format!("@{}", uri.strip_prefix("file://").unwrap_or(&uri)))
                    }
                    EmbeddedResource::Other => p.dropped.push("resource"),
                },
                ContentBlock::Unsupported => p.dropped.push("unsupported"),
            }
        }
        p.text = parts.join("\n\n");
        p
    }
}

/// A file the adapter must not write over: a data URL or a bare base64 payload with no
/// trustworthy extension. The adapter picks the extension from the mime type instead.
pub fn image_extension(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "bin",
    }
}

/// Decode standard base64 (with or without padding). `None` for anything that is not base64.
/// Small on purpose: the workspace ships no base64 crate, and the decoder is ten lines of table
/// lookups with its own test.
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b'\n' | b'\r' | b' ' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incoming_kinds_are_told_apart_by_shape() {
        assert_eq!(
            parse(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}"#),
            Some(Incoming::Request {
                id: json!(1),
                method: "initialize".into(),
                params: json!({"protocolVersion": 1})
            })
        );
        assert_eq!(
            parse(r#"{"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"s"}}"#),
            Some(Incoming::Notification {
                method: "session/cancel".into(),
                params: json!({"sessionId": "s"})
            })
        );
        assert_eq!(
            parse(r#"{"jsonrpc":"2.0","id":"7","result":{"outcome":"cancelled"}}"#),
            Some(Incoming::Response {
                id: json!("7"),
                outcome: Ok(json!({"outcome": "cancelled"}))
            })
        );
        assert_eq!(
            parse(r#"{"jsonrpc":"2.0","id":9,"error":{"code":-32603,"message":"boom"}}"#),
            Some(Incoming::Response {
                id: json!(9),
                outcome: Err((-32603, "boom".into()))
            })
        );
        assert_eq!(parse("not json"), None);
        assert_eq!(parse("[1,2]"), None, "a batch is not a message this adapter takes");
        assert_eq!(parse(r#"{"jsonrpc":"2.0"}"#), None, "neither a method nor an id");
    }

    #[test]
    fn envelopes_are_the_json_rpc_ones() {
        assert_eq!(
            result(&json!(3), json!({"ok": true})),
            r#"{"jsonrpc":"2.0","id":3,"result":{"ok":true}}"#
        );
        assert_eq!(
            error(&json!(4), INVALID_PARAMS, "no cwd"),
            r#"{"jsonrpc":"2.0","id":4,"error":{"code":-32602,"message":"no cwd"}}"#
        );
        assert_eq!(
            notification("session/update", json!({"sessionId": "s"})),
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s"}}"#
        );
        assert_eq!(
            request("tango-1", "session/request_permission", json!({})),
            r#"{"jsonrpc":"2.0","id":"tango-1","method":"session/request_permission","params":{}}"#
        );
    }

    #[test]
    fn a_prompt_reads_text_resources_and_dropped_blocks() {
        let blocks = json!([
            {"type": "text", "text": "look at this"},
            {"type": "resource_link", "uri": "file:///tmp/a.rs", "name": "a.rs"},
            {"type": "resource", "resource": {"type": "text_resource_contents", "uri": "file:///tmp/b.md", "text": "hello"}},
            {"type": "audio", "data": "...", "mimeType": "audio/wav"},
            {"type": "image", "data": "aGk=", "mimeType": "image/png"}
        ]);
        let p = Prompt::read(blocks, |data, mime| {
            assert_eq!((data, mime), ("aGk=", "image/png"));
            Some("/tmp/tango-acp-1.png".into())
        });
        assert_eq!(
            p.text,
            "look at this\n\n@/tmp/a.rs\n\n/tmp/b.md:\nhello",
            "a link is an @ mention, an embedded resource carries its text"
        );
        assert_eq!(p.images, ["/tmp/tango-acp-1.png"]);
        assert_eq!(p.dropped, ["unsupported"]);

        let p = Prompt::read(json!({"not": "an array"}), |_, _| None);
        assert_eq!(p, Prompt::default(), "no blocks, nothing invented");
    }

    #[test]
    fn base64_round_trips_against_a_known_encoding() {
        assert_eq!(base64_decode("aGk="), Some(b"hi".to_vec()));
        assert_eq!(base64_decode("aGVsbG8gd29ybGQ="), Some(b"hello world".to_vec()));
        assert_eq!(base64_decode("aGk"), Some(b"hi".to_vec()), "padding is optional");
        assert_eq!(base64_decode("aG\nk="), Some(b"hi".to_vec()), "line breaks are ignored");
        assert_eq!(base64_decode("a$k="), None);
        assert_eq!(base64_decode(""), Some(Vec::new()));
    }

    #[test]
    fn an_image_extension_comes_from_the_mime_type() {
        assert_eq!(image_extension("image/png"), "png");
        assert_eq!(image_extension("image/jpeg"), "jpg");
        assert_eq!(image_extension("image/webp"), "webp");
        assert_eq!(image_extension("application/octet-stream"), "bin");
    }
}
