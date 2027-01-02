//! Speed component implementation.
//!
//! Displays the output token throughput of recent API requests.

use super::base::{Component, ComponentFactory, ComponentOutput, RenderContext};
use crate::config::{BaseComponentConfig, Config, SpeedComponentConfig};
use crate::storage;
use async_trait::async_trait;
use serde_json::Value;

/// Speed component.
pub struct SpeedComponent {
    config: SpeedComponentConfig,
}

impl SpeedComponent {
    #[must_use]
    pub const fn new(config: SpeedComponentConfig) -> Self {
        Self { config }
    }

    fn format_speed(tokens_per_second: f64) -> String {
        if tokens_per_second < 10.0 {
            format!("{tokens_per_second:.1} tok/s")
        } else {
            format!("{tokens_per_second:.0} tok/s")
        }
    }

    async fn load_speed(ctx: &RenderContext) -> Option<f64> {
        let provided = ctx.input.extra.get("output_tokens_per_second");
        if let Some(speed) = provided.and_then(Value::as_f64) {
            return Some(speed);
        }
        // Preview must not touch real storage.
        if ctx.preview_mode {
            return None;
        }

        let session_id = ctx.input.session_id.as_deref()?;
        match storage::get_session_output_speed(session_id).await {
            Ok(speed) => speed,
            Err(err) => {
                eprintln!("Failed to load output speed: {err}");
                None
            }
        }
    }
}

#[async_trait]
impl Component for SpeedComponent {
    fn name(&self) -> &'static str {
        "speed"
    }

    fn is_enabled(&self, _ctx: &RenderContext) -> bool {
        self.config.base.enabled
    }

    async fn render(&self, ctx: &RenderContext) -> ComponentOutput {
        if !self.is_enabled(ctx) {
            return ComponentOutput::hidden();
        }

        let Some(speed) = Self::load_speed(ctx).await else {
            return ComponentOutput::hidden();
        };

        ComponentOutput::new(Self::format_speed(speed))
            .with_icon(self.select_icon(ctx).unwrap_or_default())
            .with_icon_color(&self.config.base.icon_color)
            .with_text_color(&self.config.base.text_color)
    }

    fn base_config(&self, _ctx: &RenderContext) -> Option<&BaseComponentConfig> {
        Some(&self.config.base)
    }
}

/// Factory for creating speed components.
pub struct SpeedComponentFactory;

impl ComponentFactory for SpeedComponentFactory {
    fn create(&self, config: &Config) -> Box<dyn Component> {
        Box::new(SpeedComponent::new(config.components.speed.clone()))
    }

    fn name(&self) -> &'static str {
        "speed"
    }
}
