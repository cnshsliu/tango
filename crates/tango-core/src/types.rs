//! Message/content shapes, byte-compatible with src/core/types.ts JSON (camelCase fields).
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        #[serde(rename = "mimeType")]
        mime_type: String,
        data: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    ToolCall {
        id: String,
        name: String,
        input: serde_json::Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        extra: Option<serde_json::Value>,
    },
    ToolResult {
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        content: Vec<ContentBlock>,
        #[serde(rename = "isError", skip_serializing_if = "Option::is_none")]
        is_error: Option<bool>,
    },
    Thinking {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<ContentBlock>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tool_call_round_trips_camel_case() {
        let json = r#"{"role":"assistant","content":[{"type":"tool_call","id":"c1","name":"bash","input":{"command":"echo hi"}}]}"#;
        let m: Message = serde_json::from_str(json).unwrap();
        assert_eq!(m.role, Role::Assistant);
        assert!(
            matches!(&m.content[0], ContentBlock::ToolCall { id, name, .. } if id == "c1" && name == "bash")
        );
        let back = serde_json::to_string(&m).unwrap();
        assert!(back.contains("\"tool_call\"") && back.contains("\"input\""));
    }
    #[test]
    fn tool_result_is_error_and_image_mime() {
        let json = r#"{"role":"user","content":[{"type":"tool_result","toolCallId":"c1","content":[{"type":"text","text":"ok"}],"isError":true},{"type":"image","mimeType":"image/png","data":"AA"}]}"#;
        let m: Message = serde_json::from_str(json).unwrap();
        assert!(matches!(
            &m.content[0],
            ContentBlock::ToolResult {
                is_error: Some(true),
                ..
            }
        ));
        assert!(
            matches!(&m.content[1], ContentBlock::Image { mime_type, .. } if mime_type == "image/png")
        );
    }
}
