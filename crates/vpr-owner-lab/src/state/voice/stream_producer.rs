use super::{
    ActiveTurn, Instant, LlmPort, LlmRequest, ProviderExecutionError, RealtimePhraseBuffer,
    UsageEvidence, contextual_delivery, elapsed_millis,
};
use contextual_delivery::{DeliveryDecoder, DeliveryEvent};
use std::sync::mpsc::SyncSender;

pub(super) enum LlmEvent {
    Phrase(String, Option<vpr_integration::SpeechIntent>),
    Finished {
        reply: String,
        usage: UsageEvidence,
        llm_millis: u64,
        first_meaningful_millis: Option<u64>,
    },
    Failed(ProviderExecutionError),
}

pub(super) fn produce(
    turn: &ActiveTurn,
    llm: &dyn LlmPort,
    request: &LlmRequest,
    sender: &SyncSender<LlmEvent>,
    natural_boundaries: bool,
    contextual: bool,
) {
    let started = Instant::now();
    let request = contextual_delivery::contextual_request(request, contextual);
    let mut stream = match turn.open_llm_stream(llm, &request) {
        Ok(stream) => stream,
        Err(error) => {
            let _ = sender.send(LlmEvent::Failed(error));
            return;
        }
    };
    let mut reply = String::new();
    let mut first_meaningful = None;
    let mut phrases = RealtimePhraseBuffer::with_natural_boundaries(natural_boundaries);
    let mut delivery = DeliveryDecoder::default();
    let mut intent = None;
    loop {
        let next = match stream.next_chunk() {
            Ok(chunk) => chunk,
            Err(error) => {
                let _ = sender.send(LlmEvent::Failed(error));
                return;
            }
        };
        let Some(chunk) = next else {
            break;
        };
        let events = if contextual {
            delivery.push(&chunk)
        } else {
            vec![DeliveryEvent::Text(chunk)]
        };
        for event in events {
            match event {
                DeliveryEvent::Intent(next) => {
                    // Flush the old intention before changing it, even when
                    // both spans arrived in the same provider chunk.
                    if let Some(phrase) = phrases.finish() {
                        if sender.send(LlmEvent::Phrase(phrase, intent)).is_err() {
                            return;
                        }
                    }
                    intent = Some(next);
                }
                DeliveryEvent::Text(text) => {
                    if first_meaningful.is_none() && !text.trim().is_empty() {
                        first_meaningful = Some(elapsed_millis(started));
                    }
                    reply.push_str(&text);
                    for phrase in phrases.push(&text) {
                        if sender.send(LlmEvent::Phrase(phrase, intent)).is_err() {
                            return;
                        }
                    }
                }
            }
        }
    }
    let tail = delivery.finish();
    if first_meaningful.is_none() && !tail.trim().is_empty() {
        first_meaningful = Some(elapsed_millis(started));
    }
    reply.push_str(&tail);
    for phrase in phrases.push(&tail).into_iter().chain(phrases.finish()) {
        if sender.send(LlmEvent::Phrase(phrase, intent)).is_err() {
            return;
        }
    }
    let _ = sender.send(LlmEvent::Finished {
        reply,
        usage: stream.usage(),
        llm_millis: elapsed_millis(started),
        first_meaningful_millis: first_meaningful,
    });
}
