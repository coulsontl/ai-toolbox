use super::middleware::{Middleware, PipelineContext};
use serde_json::Value;
use std::sync::Arc;

#[derive(Default, Clone)]
pub(super) struct Pipeline {
    middleware: Vec<Arc<dyn Middleware>>,
}

impl std::fmt::Debug for Pipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pipeline")
            .field("middleware_len", &self.middleware.len())
            .finish()
    }
}

impl Pipeline {
    pub(super) fn needs_outbound_stream(&self, ctx: &PipelineContext) -> bool {
        self.middleware
            .iter()
            .any(|middleware| middleware.needs_outbound_stream(ctx))
    }

    pub(super) fn new(middleware: Vec<Arc<dyn Middleware>>) -> Self {
        Self { middleware }
    }

    pub(super) fn run_inbound_request(
        &self,
        body: &mut Value,
        ctx: &mut PipelineContext,
    ) -> Result<(), String> {
        for middleware in &self.middleware {
            middleware.on_inbound_request(body, ctx)?;
        }
        Ok(())
    }

    pub(super) fn run_outbound_body(
        &self,
        body: &mut Value,
        ctx: &PipelineContext,
    ) -> Result<(), String> {
        for middleware in &self.middleware {
            middleware.on_outbound_body(body, ctx)?;
        }
        Ok(())
    }

    /// Client-facing response path: reverse order (M_n → … → M_1), AxonHub-style.
    pub(super) fn run_outbound_response(
        &self,
        body: &mut Value,
        ctx: &PipelineContext,
    ) -> Result<(), String> {
        for middleware in self.middleware.iter().rev() {
            middleware.on_outbound_response(body, ctx)?;
        }
        Ok(())
    }

    /// Client-facing stream path: reverse order (M_n → … → M_1).
    pub(super) fn run_outbound_stream(
        &self,
        chunk: &mut Value,
        ctx: &mut PipelineContext,
    ) -> Result<(), String> {
        for middleware in self.middleware.iter().rev() {
            middleware.on_outbound_stream(chunk, ctx)?;
        }
        Ok(())
    }
}
