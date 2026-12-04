//! im-hub 领域核心：配置、模型、OneBot 接入、来源管理、规则链、聚合、LLM、存储。

pub mod aggregate;
pub mod config;
pub mod filter;
pub mod ingest;
pub mod llm;
pub mod model;
pub mod onebot;
pub mod rules;
pub mod sources;
pub mod store;

pub use aggregate::{Aggregator, Batch};
pub use config::Config;
pub use filter::{evaluate, Decision};
pub use ingest::{Ingest, IngestOutcome};
pub use llm::client::LlmClient;
pub use model::{Judgement, Media, Message, Segment};
pub use rules::Rule;
pub use sources::{Scope, Source, SourceStatus};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
