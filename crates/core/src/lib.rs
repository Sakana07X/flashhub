//! im-hub 领域核心：配置、模型、OneBot 接入、来源管理、入库管线、存储。
//! 不依赖任何 Web 框架。

pub mod config;
pub mod ingest;
pub mod model;
pub mod onebot;
pub mod sources;
pub mod store;

pub use config::Config;
pub use ingest::{Ingest, IngestOutcome};
pub use model::{Judgement, Media, Message, Segment};
pub use sources::{Scope, Source, SourceStatus};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
