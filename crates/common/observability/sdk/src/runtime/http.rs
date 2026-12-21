use super::{Context, SpanKind, current_context};
use opentelemetry::trace::Status;

/// Owns one real HTTP send until its response body is consumed or the attempt is interrupted.
#[must_use]
pub struct HttpClientObservation {
    context: Context,
    status: Option<u16>,
    finished: bool,
}

impl HttpClientObservation {
    pub fn start(component: &'static str, name: &'static str, method: &str) -> Self {
        let parent = current_context();
        Self::start_with_parent(component, name, method, parent.as_ref())
    }

    pub fn start_with_parent(
        component: &'static str,
        name: impl Into<std::borrow::Cow<'static, str>>,
        method: &str,
        parent: Option<&Context>,
    ) -> Self {
        let name = name.into();
        let context = match parent {
            Some(parent) => parent.child(name, SpanKind::Client),
            None => Context::root_with_kind(component, name, SpanKind::Client),
        };
        context.set_attribute("http.request.method", method.to_owned());
        context.record_start();
        Self {
            context,
            status: None,
            finished: false,
        }
    }

    pub fn context(&self) -> &Context {
        &self.context
    }

    pub fn response_status(&mut self, status: u16) {
        self.status = Some(status);
        self.context
            .set_attribute("http.response.status_code", i64::from(status));
    }

    pub fn finish(mut self, status: u16) {
        self.finished = true;
        self.context.finish_http(status);
    }

    pub fn finish_response(mut self) {
        self.finished = true;
        if let Some(status) = self.status {
            self.context.finish_http(status);
        } else {
            self.context.complete("completed");
        }
    }

    pub fn fail(self, error_type: &'static str) {
        self.fail_with_outcome("failed", error_type);
    }

    pub fn fail_with_outcome(mut self, outcome: &'static str, error_type: &'static str) {
        self.finished = true;
        self.context.set_attribute("error.type", error_type);
        self.context
            .complete_with_status(outcome, Status::error(error_type));
    }
}

impl Drop for HttpClientObservation {
    fn drop(&mut self) {
        if !self.finished {
            self.context.complete("cancelled");
        }
    }
}
