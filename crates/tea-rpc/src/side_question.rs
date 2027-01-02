//! The main conversation as context for a side question.
//!
//! A side question has no tools and a system prompt of its own. Anthropic
//! refuses tool calls in a request without tools, and the newest models refuse
//! thinking that belongs to another prompt.

use std::collections::HashMap;
use tea_protocol::{Block, Message, Role};

/// The conversation with its tool calls and their results as plain text.
pub(crate) fn in_plain_text(conversation: Vec<Message>) -> Vec<Message> {
    let mut names = HashMap::new();
    let mut plain = Vec::new();
    for mut message in conversation.into_iter().filter(|message| message.role != Role::System) {
        let (mut texts, mut images) = (Vec::new(), Vec::new());
        for block in std::mem::take(&mut message.content) {
            match block {
                Block::Text { text } => texts.push(text),
                Block::Image { .. } => images.push(block),
                Block::Reasoning { .. } | Block::RedactedReasoning { .. } => {}
                Block::ToolCall { id, name, arguments } => {
                    texts.push(format!("[called {name} with {arguments}]"));
                    names.insert(id, name);
                }
                Block::ToolResult { call_id, content, is_error } => {
                    let name = names.get(&call_id).map_or("a tool", String::as_str);
                    texts.push(format!("[{} of {name}]", if is_error { "error" } else { "result" }));
                    for part in content {
                        match part {
                            Block::Text { text } => texts.push(text),
                            image @ Block::Image { .. } => images.push(image),
                            _ => {}
                        }
                    }
                }
            }
        }
        texts.retain(|text| !text.trim().is_empty());
        if !texts.is_empty() {
            message.content.push(Block::text(texts.join("\n")));
        }
        message.content.extend(images);
        if !message.content.is_empty() {
            plain.push(message);
        }
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tools_and_thinking_become_text_or_go() {
        let image = Block::Image { media_type: "image/png".into(), data: "aGk=".into() };
        let call = |id: &str, name: &str| Block::ToolCall { id: id.into(), name: name.into(), arguments: json!({"path": "a.rs"}) };
        let result = |id: &str, content: Vec<Block>, is_error| Block::ToolResult { call_id: id.into(), content, is_error };
        let thought = || Block::Reasoning { text: "hm".into(), signature: Some("sig".into()) };
        let conversation = vec![
            Message::system("main prompt"),
            Message::user_blocks(vec![Block::text("what is this?"), image.clone()]),
            Message::assistant(vec![thought(), Block::text("I will look."), call("c1", "read"), call("c2", "screenshot")]),
            Message::user_blocks(vec![result("c1", vec![Block::text("no such file")], true), result("c2", vec![Block::text("taken"), image.clone()], false)]),
            Message::assistant(vec![thought(), Block::RedactedReasoning { data: "eA==".into() }]),
        ];
        let expected = vec![
            (Role::User, vec![Block::text("what is this?"), image.clone()]),
            (Role::Assistant, vec![Block::text("I will look.\n[called read with {\"path\":\"a.rs\"}]\n[called screenshot with {\"path\":\"a.rs\"}]")]),
            (Role::User, vec![Block::text("[error of read]\nno such file\n[result of screenshot]\ntaken"), image]),
        ];
        let plain: Vec<_> = in_plain_text(conversation).into_iter().map(|message| (message.role, message.content)).collect();
        assert_eq!(plain, expected);
    }
}
