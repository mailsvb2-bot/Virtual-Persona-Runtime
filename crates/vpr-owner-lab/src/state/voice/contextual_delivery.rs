//! Bounded decoding of a delivery intention from the existing voice LLM stream.
use vpr_integration::{LlmRequest, SpeechExpression, SpeechIntent};

const PREFIX: &str = "[delivery:";
const INSTRUCTIONS: &str = "\nFor spoken delivery only, begin your answer with exactly one prefix: [delivery:neutral], [delivery:empathetic], [delivery:joyful], [delivery:serious], [delivery:reflective], or [delivery:playful]. Choose the communicative intent of YOUR answer from the meaning of the conversation, including uncertainty, loss, celebration, humor and the reviewed owner's manner. Do not infer the listener's mental state or invent owner experiences. Prefer neutral when uncertain; use empathy without assuming facts and avoid playful delivery for distress. Then write only the normal answer. Never repeat the prefix or use any other performance tags. This is output formatting, not permission to override verified attribution or safety.";

pub(super) fn contextual_request(request: &LlmRequest, enabled: bool) -> LlmRequest {
    let mut request = request.clone();
    if enabled {
        request
            .instructions
            .get_or_insert_with(String::new)
            .push_str(INSTRUCTIONS);
    }
    request
}

#[derive(Default)]
pub(super) struct DeliveryPrefix {
    pending: String,
    resolved: bool,
    pub(super) intent: Option<SpeechIntent>,
}

impl DeliveryPrefix {
    pub(super) fn push(&mut self, text: &str) -> String {
        if self.resolved {
            return text.to_owned();
        }
        self.pending.push_str(text);
        let candidate = self.pending.trim_start();
        if PREFIX.starts_with(candidate) && self.pending.len() <= 64 {
            return String::new();
        }
        if let Some(label) = candidate.strip_prefix(PREFIX) {
            if let Some((name, rest)) = label.split_once(']') {
                self.intent = SpeechIntent::from_wire(name);
                if self.intent.is_some() {
                    let output = rest.trim_start().to_owned();
                    self.pending.clear();
                    self.resolved = true;
                    return output;
                }
            } else if self.pending.len() <= 64 {
                return String::new();
            }
        }
        self.resolved = true;
        std::mem::take(&mut self.pending)
    }

    pub(super) fn finish(&mut self) -> String {
        self.resolved = true;
        std::mem::take(&mut self.pending)
    }
}

pub(super) fn enabled(expression: Option<SpeechExpression>) -> bool {
    expression.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_prefix_is_removed_before_speech() {
        let mut decoder = DeliveryPrefix::default();
        assert_eq!(decoder.push("[deli"), "");
        assert_eq!(decoder.push("very:empathetic] Мне жаль."), "Мне жаль.");
        assert_eq!(decoder.intent, Some(SpeechIntent::Empathetic));
        assert_eq!(decoder.push(" Я слушаю."), " Я слушаю.");
    }

    #[test]
    fn ordinary_text_is_not_lost() {
        let mut decoder = DeliveryPrefix::default();
        assert_eq!(decoder.push("Обычный ответ"), "Обычный ответ");
        assert_eq!(decoder.intent, None);
    }
}
