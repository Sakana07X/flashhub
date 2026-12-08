//! FlashHub 领域核心：配置、模型、OneBot、来源、规则、聚合、LLM、推送、存储。

pub mod aggregate;
pub mod bot;
pub mod config;
pub mod devices;
pub mod filter;
pub mod ingest;
pub mod llm;
pub mod model;
pub mod onebot;
pub mod outbound;
pub mod outbox;
pub mod persona;
pub mod push;
pub mod qa;
pub mod rules;
pub mod runtime;
pub mod sources;
pub mod store;
pub mod updater;

pub use aggregate::{Aggregator, Batch};
pub use config::Config;
pub use filter::{Decision, evaluate};
pub use ingest::{Ingest, IngestOutcome};
pub use llm::client::LlmClient;
pub use model::{Judgement, Media, Message, Segment};
pub use onebot::api::OneBotHttp;
pub use push::{PushPayload, PushService};
pub use rules::Rule;
pub use sources::{Scope, Source, SourceStatus};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
