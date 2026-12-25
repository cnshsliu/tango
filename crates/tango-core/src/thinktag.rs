//! Splits inline `<think>…</think>` reasoning out of a model's text stream.
//!
//! Some OpenAI-compatible gateways (and models prompted to reason through tags) put their
//! reasoning in the `content` field wrapped in XML think tags instead of a separate
//! `reasoning_content` field. Those tags are not part of the answer: the text inside goes to
//! the thinking channel (shown collapsed) and the tags never reach the reply. A stray closing
//! tag with no opening tag is dropped too, so a gateway that strips the opener does not leak
//! `</think>` into the text.
//!
//! The splitter is streaming: a tag may be cut across deltas (`<thi` + `nk>`), so a tail that
//! could still become a tag is held back until the next delta or [`ThinkSplitter::finish`].

const OPEN: &[&str] = &["<think>", "<thinking>"];
const CLOSE: &[&str] = &["</think>", "</thinking>"];

/// Splits content deltas into (thinking, answer) text across chunks.
#[derive(Default)]
pub struct ThinkSplitter {
    in_think: bool,
    /// A tail that may still grow into a tag once the next delta arrives.
    pending: String,
}

impl ThinkSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one content delta; returns the thinking and answer text it yields, in order.
    pub fn push(&mut self, delta: &str) -> (String, String) {
        if delta.is_empty() && self.pending.is_empty() {
            return (String::new(), String::new());
        }
        let mut buf = std::mem::take(&mut self.pending);
        buf.push_str(delta);
        self.scan(&buf)
    }

    /// End of the stream: a held-back partial tag is literal text for the channel it was in.
    pub fn finish(&mut self) -> (String, String) {
        let rest = std::mem::take(&mut self.pending);
        if rest.is_empty() {
            (String::new(), String::new())
        } else if self.in_think {
            (rest, String::new())
        } else {
            (String::new(), rest)
        }
    }

    fn scan(&mut self, buf: &str) -> (String, String) {
        let mut thinking = String::new();
        let mut text = String::new();
        let mut rest = buf;
        while !rest.is_empty() {
            let lower = rest.to_ascii_lowercase();
            if !self.in_think {
                // Earliest of an opening tag, or a stray closing tag to drop.
                let mut hit: Option<(usize, usize, bool)> = None;
                for (tags, opening) in [(OPEN, true), (CLOSE, false)] {
                    for tag in tags {
                        if let Some(p) = lower.find(tag) {
                            if hit.map_or(true, |(hp, _, _)| p < hp) {
                                hit = Some((p, tag.len(), opening));
                            }
                        }
                    }
                }
                match hit {
                    Some((p, len, opening)) => {
                        text.push_str(&rest[..p]);
                        rest = &rest[p + len..];
                        self.in_think = opening;
                    }
                    None => {
                        let keep = tag_prefix_tail(&lower, [OPEN, CLOSE].concat().as_slice());
                        let cut = rest.len() - keep;
                        text.push_str(&rest[..cut]);
                        self.pending = rest[cut..].to_string();
                        break;
                    }
                }
            } else {
                let mut hit: Option<(usize, usize)> = None;
                for tag in CLOSE {
                    if let Some(p) = lower.find(tag) {
                        if hit.map_or(true, |(hp, _)| p < hp) {
                            hit = Some((p, tag.len()));
                        }
                    }
                }
                match hit {
                    Some((p, len)) => {
                        thinking.push_str(&rest[..p]);
                        rest = &rest[p + len..];
                        self.in_think = false;
                    }
                    None => {
                        let keep = tag_prefix_tail(&lower, CLOSE);
                        let cut = rest.len() - keep;
                        thinking.push_str(&rest[..cut]);
                        self.pending = rest[cut..].to_string();
                        break;
                    }
                }
            }
        }
        (thinking, text)
    }
}

/// The length of the longest suffix of `lower` that is a proper prefix of any tag.
fn tag_prefix_tail(lower: &str, tags: &[&str]) -> usize {
    let mut best = 0;
    for tag in tags {
        let max = (tag.len() - 1).min(lower.len());
        for k in 1..=max {
            if lower.ends_with(&tag[..k]) {
                best = best.max(k);
            }
        }
    }
    best
}

/// Split a complete text block into (thinking, answer). Convenience for non-streaming callers
/// (persisted history, transcripts): a text block written before the stream fold split tags.
pub fn split_text(text: &str) -> (String, String) {
    let mut s = ThinkSplitter::new();
    let (mut th, mut tx) = s.push(text);
    let (tail_th, tail_tx) = s.finish();
    th.push_str(&tail_th);
    tx.push_str(&tail_tx);
    (th, tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(chunks: &[&str]) -> (String, String) {
        let mut s = ThinkSplitter::new();
        let mut th = String::new();
        let mut tx = String::new();
        for c in chunks {
            let (a, b) = s.push(c);
            th.push_str(&a);
            tx.push_str(&b);
        }
        let (a, b) = s.finish();
        th.push_str(&a);
        tx.push_str(&b);
        (th, tx)
    }

    #[test]
    fn split_text_handles_a_whole_persisted_block() {
        assert_eq!(
            split_text("answer\n<thinking>later reasoning"),
            ("later reasoning".to_string(), "answer\n".to_string())
        );
        assert_eq!(
            split_text("<think>why</think>done"),
            ("why".to_string(), "done".to_string())
        );
        assert_eq!(split_text("plain"), (String::new(), "plain".to_string()));
    }

    #[test]
    fn plain_text_passes_through_unchanged() {
        assert_eq!(
            run(&["hello ", "world", "<", "not a tag"]),
            (String::new(), "hello world<not a tag".to_string())
        );
    }

    #[test]
    fn inline_think_moves_to_the_thinking_channel() {
        assert_eq!(
            run(&["<think>reasoning</think>answer"]),
            ("reasoning".to_string(), "answer".to_string())
        );
    }

    #[test]
    fn a_tag_split_across_deltas_is_still_recognised() {
        assert_eq!(
            run(&["<thi", "nk>rea", "son", "</thi", "nk>ans", "wer"]),
            ("reason".to_string(), "answer".to_string())
        );
    }

    #[test]
    fn a_stray_closing_tag_is_dropped() {
        assert_eq!(
            run(&["answer</think>"]),
            (String::new(), "answer".to_string())
        );
    }

    #[test]
    fn thinking_before_text_with_multiple_blocks() {
        assert_eq!(
            run(&["<think>one</think>first<thinking>two</thinking>second"]),
            ("onetwo".to_string(), "firstsecond".to_string())
        );
    }

    #[test]
    fn an_unclosed_think_keeps_everything_in_thinking() {
        assert_eq!(
            run(&["<think>still reasoning"]),
            ("still reasoning".to_string(), String::new())
        );
    }

    #[test]
    fn a_trailing_partial_tag_flushes_as_text() {
        assert_eq!(
            run(&["answer <thi"]),
            (String::new(), "answer <thi".to_string())
        );
    }
}
