pub mod client;
pub mod prompt;

use crate::aggregate::Batch;
use crate::model::Judgement;
use client::LlmClient;

/// 对一批消息做重要性判定。失败返回 Err，由调用方降级处理。
pub async fn judge(client: &LlmClient, batch: &Batch) -> anyhow::Result<Judgement> {
    let user = prompt::build_user(batch);
    let raw = client.chat(prompt::SYSTEM, &user).await?;
    prompt::parse(&raw).ok_or_else(|| anyhow::anyhow!("无法解析模型输出: {}", truncate(&raw, 200)))
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}
