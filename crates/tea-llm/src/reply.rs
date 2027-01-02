//! The reply of a model, put together from its stream.

use crate::provider::StreamEvent;
use tea_protocol::{Block, FinishReason, ToolCall, Usage};

/// What has arrived of a reply. The blocks keep the order and the limits that
/// the provider gave them: Claude wants them back as they were, or it refuses
/// the next request.
#[derive(Debug, Clone, Default)]
pub struct Reply {
    pub blocks: Vec<Block>,
    pub usage: Option<Usage>,
    pub finish_reason: Option<FinishReason>,
    /// Whether the last block can still grow.
    open: bool,
}

impl Reply {
    pub fn add(&mut self, event: StreamEvent) {
        match (event, self.blocks.last_mut().filter(|_| self.open)) {
            (StreamEvent::TextDelta { text } | StreamEvent::ReasoningDelta { text }, _) if text.is_empty() => {}
            (StreamEvent::TextDelta { text }, Some(Block::Text { text: all })) => all.push_str(&text),
            (StreamEvent::TextDelta { text }, _) => self.begin(Block::Text { text }),
            (StreamEvent::ReasoningDelta { text }, Some(Block::Reasoning { text: all, .. })) => all.push_str(&text),
            (StreamEvent::ReasoningDelta { text }, _) => self.begin(Block::Reasoning { text, signature: None }),
            (StreamEvent::ReasoningSignature { signature }, Some(Block::Reasoning { signature: all, .. })) => all.get_or_insert_default().push_str(&signature),
            (StreamEvent::ReasoningSignature { signature }, _) => self.begin(Block::Reasoning { text: String::new(), signature: Some(signature) }),
            (StreamEvent::RedactedReasoning { data }, _) => self.push(Block::RedactedReasoning { data }),
            (StreamEvent::BlockEnd, _) => self.open = false,
            (StreamEvent::ToolCallDone { id, name, arguments }, _) => self.push(Block::ToolCall { id, name, arguments }),
            // Anthropic reports the input at the start and the output at the
            // end, others everything at once. A later part with zeros does not
            // erase what came before.
            (StreamEvent::Usage { usage }, _) => match &mut self.usage {
                Some(all) => all.merge_max(&usage),
                None => self.usage = Some(usage),
            },
            (StreamEvent::Finish { reason, .. }, _) => self.finish_reason = Some(reason),
            (StreamEvent::ToolCallStart { .. } | StreamEvent::ToolCallArgsDelta { .. }, _) => {}
        }
    }

    fn begin(&mut self, block: Block) {
        self.blocks.push(block);
        self.open = true;
    }

    fn push(&mut self, block: Block) {
        self.blocks.push(block);
        self.open = false;
    }

    pub fn text(&self) -> String {
        paragraphs(self.blocks.iter().filter_map(Block::as_text))
    }

    pub fn reasoning(&self) -> String {
        paragraphs(self.blocks.iter().filter_map(|block| match block {
            Block::Reasoning { text, .. } => Some(text.as_str()),
            _ => None,
        }))
    }

    /// The signature of the first thinking that has one.
    pub fn signature(&self) -> Option<&str> {
        self.blocks.iter().find_map(|block| match block {
            Block::Reasoning { signature, .. } => signature.as_deref(),
            _ => None,
        })
    }

    pub fn calls(&self) -> Vec<ToolCall> {
        let call = |block: &Block| match block.clone() {
            Block::ToolCall { id, name, arguments } => Some(ToolCall { id, name, arguments }),
            _ => None,
        };
        self.blocks.iter().filter_map(call).collect()
    }

    /// Calls of a reply that was cut off or refused are not run. Without their
    /// results they may not stay in the history either.
    pub fn drop_calls(&mut self) {
        self.blocks.retain(|block| !matches!(block, Block::ToolCall { .. }));
    }
}

/// Blocks that follow each other as one text. What was one block in the stream
/// of a provider that does not mark the ends stays as it was.
fn paragraphs<'a>(parts: impl Iterator<Item = &'a str>) -> String {
    let mut all = String::new();
    for part in parts.filter(|part| !part.is_empty()) {
        if !all.is_empty() && !all.ends_with(char::is_whitespace) && !part.starts_with(char::is_whitespace) {
            all.push_str("\n\n");
        }
        all.push_str(part);
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(events: Vec<StreamEvent>) -> Reply {
        let mut reply = Reply::default();
        events.into_iter().for_each(|event| reply.add(event));
        reply
    }

    fn thinking(text: &str) -> StreamEvent {
        StreamEvent::ReasoningDelta { text: text.into() }
    }

    fn signature(signature: &str) -> StreamEvent {
        StreamEvent::ReasoningSignature { signature: signature.into() }
    }

    #[test]
    fn blocks_keep_their_order_and_their_limits() {
        let call = || StreamEvent::tool_call_done("c1", "read", serde_json::json!({"path": "a"}));
        let all = reply(vec![
            thinking("first, "),
            thinking("look"),
            signature("sig-1"),
            StreamEvent::BlockEnd,
            StreamEvent::text("I will "),
            StreamEvent::text("look."),
            StreamEvent::BlockEnd,
            // Two in a row, without their text.
            signature("sig-"),
            signature("2"),
            StreamEvent::BlockEnd,
            signature("sig-3"),
            StreamEvent::BlockEnd,
            StreamEvent::RedactedReasoning { data: "secret".into() },
            StreamEvent::BlockEnd,
            StreamEvent::text("Now."),
            call(),
            StreamEvent::finish(FinishReason::ToolCalls),
        ]);
        let reasoning = |text: &str, signature: &str| Block::Reasoning { text: text.into(), signature: Some(signature.into()) };
        let arguments = serde_json::json!({"path": "a"});
        assert_eq!(
            all.blocks,
            [
                reasoning("first, look", "sig-1"),
                Block::text("I will look."),
                reasoning("", "sig-2"),
                reasoning("", "sig-3"),
                Block::RedactedReasoning { data: "secret".into() },
                Block::text("Now."),
                Block::ToolCall { id: "c1".into(), name: "read".into(), arguments: arguments.clone() },
            ]
        );
        assert_eq!((all.text().as_str(), all.reasoning().as_str(), all.signature()), ("I will look.\n\nNow.", "first, look", Some("sig-1")));
        assert_eq!(all.calls(), [ToolCall { id: "c1".into(), name: "read".into(), arguments }]);

        let mut cut_off = all;
        cut_off.drop_calls();
        assert!(cut_off.calls().is_empty() && cut_off.blocks.len() == 6);
    }

    #[test]
    fn a_stream_without_marks_is_one_text() {
        let all = reply(vec![thinking("a"), thinking("b"), StreamEvent::text("one"), StreamEvent::text(" two"), thinking("c"), StreamEvent::text(" three")]);
        assert_eq!((all.text().as_str(), all.reasoning().as_str()), ("one two three", "ab\n\nc"));
    }

    #[test]
    fn usage_comes_in_parts() {
        let part = |input_tokens, output_tokens| StreamEvent::Usage { usage: Usage { input_tokens, output_tokens, ..Usage::default() } };
        let usage = reply(vec![part(900, 1), part(0, 42)]).usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (900, 42));
    }
}
