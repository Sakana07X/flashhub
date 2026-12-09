pub mod client;
pub mod models;
pub mod prompt;

use crate::aggregate::Batch;
use crate::model::Judgement;
use client::LlmClient;

/// 对一批消息做重要性判定。失败返回 Err，由调用方降级处理。
pub async fn judge(client: &LlmClient, batch: &Batch) -> anyhow::Result<Judgement> {
    let categories = crate::runtime::default_categories();
    judge_with_categories(client, batch, &categories).await
}

/// 使用自定义分类列表对一批消息做重要性判定。
pub async fn judge_with_categories(
    client: &LlmClient,
    batch: &Batch,
    categories: &[String],
) -> anyhow::Result<Judgement> {
    judge_with_context(client, batch, categories, 480, None).await
}

/// 注入本地参考时间与真实群名对一批消息做重要性判定。
pub async fn judge_with_context(
    client: &LlmClient,
    batch: &Batch,
    categories: &[String],
    tz_offset_minutes: i32,
    reference_ms: Option<i64>,
) -> anyhow::Result<Judgement> {
    let system = prompt::system_prompt(categories);
    let user = prompt::build_user_with_context(batch, tz_offset_minutes, reference_ms);
    // OpenCode Go 需要稳定业务会话 ID：按群号派生匿名 ID，群号本身绝不出现在请求头里。
    let scoped = client.with_session(client::make_session_id("judge", &batch.group_id));
    let raw = scoped.chat(&system, &user).await?;
    prompt::parse(&raw).ok_or_else(|| anyhow::anyhow!("无法解析模型输出: {}", truncate(&raw, 200)))
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}
