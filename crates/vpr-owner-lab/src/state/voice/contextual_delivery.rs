//! Bounded decoding of delivery intentions from the existing voice LLM stream.
use vpr_integration::{LlmRequest, SpeechExpression, SpeechIntent};

const PREFIX: &str = "[delivery:";
const MAX_LABEL_BYTES: usize = 32;
const INSTRUCTIONS: &str = "\nFor spoken delivery only, use one of [delivery:neutral], [delivery:empathetic], [delivery:joyful], [delivery:serious], [delivery:reflective], [delivery:playful] before the first spoken phrase. At a natural sentence boundary you may emit another of these exact labels to change the intention of the following words. Choose the communicative intent of YOUR answer from the meaning of the conversation, uncertainty, loss, celebration, humor and the reviewed owner's manner. Do not infer the listener's mental state or invent owner experiences. Prefer neutral when uncertain; avoid playful delivery for distress. Do not quote the control labels, use other performance tags, or add stage directions. This is output formatting, not permission to override verified attribution or safety.";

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

pub(super) enum DeliveryEvent {
    Text(String),
    Intent(SpeechIntent),
}

/// Retain only a possible partial marker across provider chunks.
#[derive(Default)]
pub(super) struct DeliveryDecoder {
    pending: String,
}

impl DeliveryDecoder {
    pub(super) fn push(&mut self, text: &str) -> Vec<DeliveryEvent> {
        self.pending.push_str(text);
        let mut events = Vec::new();
        loop {
            let Some(start) = self.pending.find(PREFIX) else {
                let keep = (1..PREFIX.len())
                    .rev()
                    .find(|&length| self.pending.ends_with(&PREFIX[..length]))
                    .unwrap_or(0);
                let tail = self.pending.split_off(self.pending.len() - keep);
                let text = std::mem::replace(&mut self.pending, tail);
                if !text.is_empty() {
                    events.push(DeliveryEvent::Text(text));
                }
                break;
            };
            if start > 0 {
                let tail = self.pending.split_off(start);
                events.push(DeliveryEvent::Text(std::mem::replace(
                    &mut self.pending,
                    tail,
                )));
            }
            if let Some(end) = self.pending.find(']') {
                if end <= MAX_LABEL_BYTES {
                    let name = &self.pending[PREFIX.len()..end];
                    if let Some(intent) = SpeechIntent::from_wire(name) {
                        events.push(DeliveryEvent::Intent(intent));
                        self.pending.drain(..=end);
                        continue;
                    }
                }
            } else if self.pending.len() <= MAX_LABEL_BYTES {
                break;
            }
            // An unrecognized or overlong label is ordinary text, not a command.
            events.push(DeliveryEvent::Text(self.pending.drain(..1).collect()));
        }
        events
    }

    pub(super) fn finish(&mut self) -> String {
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
    fn split_markers_preserve_order_and_text() {
        let mut decoder = DeliveryDecoder::default();
        assert!(decoder.push("[deli").is_empty());
        let events = decoder.push("very:empathetic]Мне жаль.[delivery:joyful]Рад за вас.");
        assert!(matches!(
            events.first(),
            Some(DeliveryEvent::Intent(SpeechIntent::Empathetic))
        ));
        assert!(matches!(&events[1], DeliveryEvent::Text(text) if text == "Мне жаль."));
        assert!(matches!(
            events.get(2),
            Some(DeliveryEvent::Intent(SpeechIntent::Joyful))
        ));
        assert!(matches!(&events[3], DeliveryEvent::Text(text) if text == "Рад за вас."));
        assert!(decoder.finish().is_empty());
    }

    #[test]
    fn ordinary_text_is_not_lost() {
        let mut decoder = DeliveryDecoder::default();
        let events = decoder.push("Обычный ответ [");
        assert!(matches!(&events[0], DeliveryEvent::Text(text) if text == "Обычный ответ "));
        assert_eq!(decoder.finish(), "[");
    }
}
