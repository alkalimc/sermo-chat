//! One measurement per model attempt, including pre-stream failures, retries and
//! cancellation. Never retain a request, response, model name or tool arguments.
use super::{Agent, Error, Response, Turn, context_exceeded, diag};
use diag::Event;
use tokio::time::Instant;

pub(super) fn classify(error: &Error) -> Event {
    match error {
        Error::RateLimited { .. } => Event::RateLimited,
        Error::TimedOut { .. } => Event::TimedOut,
        Error::DocumentRejected => Event::UnsupportedDocument,
        Error::ImageRejected { .. } => Event::UnsupportedImage,
        Error::Endpoint { detail } if context_exceeded(detail) => Event::ContextExceeded,
        Error::Endpoint { .. } => Event::Endpoint,
        Error::Keychain(_) => Event::Keychain,
        Error::NoEndpoint => Event::NoEndpoint,
        _ => Event::Failed,
    }
}

pub(super) struct Attempt<'a> {
    pub row: diag::Record,
    started: Instant,
    agent: &'a Agent,
}

impl<'a> Attempt<'a> {
    pub fn new(
        agent: &'a Agent,
        turn: &Turn,
        started: Instant,
        request: &model::Request,
        compacted: bool,
    ) -> Self {
        let mut row = agent.turn_record(turn, Event::Cancelled);
        row.operation = Some(diag::Operation::ModelRequest);
        row.messages = Some(request.messages.len() as u32);
        row.streaming = Some(request.streams_deltas());
        row.compacted = Some(compacted);
        Self {
            row,
            agent,
            started,
        }
    }

    pub fn complete(mut self, reply: &Response) {
        self.row.event = Event::Completed;
        self.row.tool_calls = Some(reply.tool_calls().count() as u32);
        let usage = reply.usage;
        let input = usage
            .uncached_in
            .saturating_add(usage.cached_in)
            .saturating_add(usage.cache_write_in);
        if input > 0 || usage.output > 0 {
            self.row.input_tokens = Some(input);
            self.row.cache_read_tokens = Some(usage.cached_in);
            self.row.cache_write_tokens = Some(usage.cache_write_in);
            self.row.output_tokens = Some(usage.output);
        }
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        self.row.at_ms = self.agent.now().ms;
        self.row.elapsed_ms = Some(self.started.elapsed().as_millis() as u64);
        diag::record(&self.agent.config.logs, self.row);
    }
}
