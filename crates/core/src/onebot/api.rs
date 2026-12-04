//! OneBot v11 HTTP API 的最小封装。

use serde_json::json;
use std::time::Duration;

#[derive(Clone)]
pub struct OneBotHttp {
    base: String,
    token: Option<String>,
    http: reqwest::Client,
}

impl OneBotHttp {
    pub fn new(base: impl Into<String>, token: Option<String>) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self {
            base: base.into().trim_end_matches('/').to_string(),
            token,
            http,
        })
    }

    async fn call(
        &self,
        action: &str,
        body: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        let url = format!("{}/{}", self.base, action);
        let mut req = self.http.post(url).json(&body);
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            anyhow::bail!("OneBot {} -> {}: {}", action, status, truncate(&text, 200));
        }
        let v: serde_json::Value = serde_json::from_str(&text)?;
        if v.get("status").and_then(|s| s.as_str()) == Some("failed") {
            anyhow::bail!("OneBot {} 失败: {}", action, truncate(&text, 200));
        }
        Ok(v)
    }

    pub async fn send_private_msg(&self, user_id: &str, text: &str) -> anyhow::Result<()> {
        self.call(
            "send_private_msg",
            json!({ "user_id": parse_id(user_id), "message": text }),
        )
        .await
        .map(|_| ())
    }

    pub async fn send_group_msg(&self, group_id: &str, text: &str) -> anyhow::Result<()> {
        self.call(
            "send_group_msg",
            json!({ "group_id": parse_id(group_id), "message": text }),
        )
        .await
        .map(|_| ())
    }

    /// 发送私聊消息并返回 OneBot message_id（发送回执用）。
    pub async fn send_private_msg_id(
        &self,
        user_id: &str,
        text: &str,
    ) -> anyhow::Result<Option<i64>> {
        let v = self
            .call(
                "send_private_msg",
                json!({ "user_id": parse_id(user_id), "message": text }),
            )
            .await?;
        Ok(v["data"]["message_id"].as_i64())
    }

    /// 发送群消息并返回 OneBot message_id。
    pub async fn send_group_msg_id(
        &self,
        group_id: &str,
        text: &str,
    ) -> anyhow::Result<Option<i64>> {
        let v = self
            .call(
                "send_group_msg",
                json!({ "group_id": parse_id(group_id), "message": text }),
            )
            .await?;
        Ok(v["data"]["message_id"].as_i64())
    }

    pub async fn get_login_info(&self) -> anyhow::Result<(String, String)> {
        let v = self.call("get_login_info", json!({})).await?;
        let uid = v["data"]["user_id"]
            .to_string()
            .trim_matches('"')
            .to_string();
        let nick = v["data"]["nickname"].as_str().unwrap_or("").to_string();
        Ok((uid, nick))
    }
}

fn parse_id(s: &str) -> serde_json::Value {
    match s.parse::<i64>() {
        Ok(n) => json!(n),
        Err(_) => json!(s),
    }
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}
