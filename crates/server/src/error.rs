use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use zaobot_core::CoreError;

#[derive(Debug)]
pub enum ApiError {
    Unauthorized,
    /// 会话因空闲超时失效。与普通 Unauthorized 分开，响应里带 `code`，
    /// 客户端才能提示「长时间未操作」而不是笼统的会话过期。
    SessionIdleExpired,
    /// `must_change_password=true` 时，除少数自服务接口外的受保护 API。
    MustChangePassword,
    /// 窄范围再认证的当前密码错误。400 而不是 401：401 会被前端当作
    /// 「会话过期」踢回登录页，而这里会话本身是好的。也不增加登录锁定计数。
    ReauthFailed,
    /// 危险操作需要当前密码，但请求里缺失或为空。400：前端据此弹密码框
    /// 并允许带密码重试；服务端此时没有创建运行记录或改任何状态。
    ReauthRequired,
    /// 危险剧本不允许创建/更新为定时任务，也不允许定时「立即执行」。
    ReauthNotSchedulable,
    /// `confirm_only` 剧本的真实执行缺少逐字输入的对象名（或输入不符）。
    /// 400：前端据此重新弹出键入确认框；服务端此时没有创建运行记录。
    /// 预演不校验，与 `ReauthRequired` 的预演豁免一致。
    ConfirmRequired,
    /// 登录时用户名或密码错误。与 Unauthorized 分开，
    /// 否则前端会把「密码打错了」显示成「会话过期」，用户以为是浏览器问题。
    BadCredentials,
    BadRequest(String),
    /// Stable machine-readable API error (ZAO-01 contract).
    Coded {
        status: StatusCode,
        code: &'static str,
        message: String,
    },
    Locked {
        retry_after: i64,
    },
    /// Stable machine-readable 429 with `Retry-After`, used by v1 pairing
    /// rate limits. Body shape matches `Coded` (`error`/`code`).
    RateLimited {
        code: &'static str,
        message: String,
        retry_after: i64,
    },
    NotFound(String),
    Internal(String),
    /// 跨站等策略拒绝。
    Forbidden(String),
    /// 处理时间超过上限。
    Timeout,
    /// 资源闸门饱和（例如口令校验并发已满）。
    Busy(String),
}

impl ApiError {
    pub fn internal(e: impl std::fmt::Display) -> Self {
        ApiError::Internal(e.to_string())
    }
}

impl From<CoreError> for ApiError {
    fn from(e: CoreError) -> Self {
        match e {
            CoreError::NotFound(what) => ApiError::NotFound(what),
            CoreError::Invalid(msg) => ApiError::BadRequest(msg),
            other => {
                tracing::error!(error = %other, "内部错误");
                ApiError::Internal(other.to_string())
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, msg, hint, code) = match self {
            ApiError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "未登录或会话已过期".to_string(),
                Some("重新登录".to_string()),
                None,
            ),
            ApiError::SessionIdleExpired => (
                StatusCode::UNAUTHORIZED,
                "会话因长时间未操作已过期".to_string(),
                Some("请重新登录".to_string()),
                Some("session_idle_timeout"),
            ),
            ApiError::MustChangePassword => (
                StatusCode::FORBIDDEN,
                "初始密码尚未修改".to_string(),
                Some("请先修改初始密码".to_string()),
                Some("must_change_password"),
            ),
            ApiError::ReauthFailed => (
                StatusCode::BAD_REQUEST,
                "当前密码不正确".to_string(),
                Some("请重新输入当前密码".to_string()),
                Some("reauth_failed"),
            ),
            ApiError::ReauthRequired => (
                StatusCode::BAD_REQUEST,
                "该操作需要输入当前密码".to_string(),
                Some("危险操作需要重新验证当前密码；密码只用于本次请求".to_string()),
                Some("reauth_required"),
            ),
            ApiError::ReauthNotSchedulable => (
                StatusCode::BAD_REQUEST,
                "该剧本需要手动再认证，不能定时执行".to_string(),
                Some("请在剧本库手动执行；定时任务到点无人在场输入密码".to_string()),
                Some("reauth_not_schedulable"),
            ),
            ApiError::ConfirmRequired => (
                StatusCode::BAD_REQUEST,
                "需要逐字输入对象名确认".to_string(),
                Some(
                    "危险删除需要逐字输入对象名；预演不需要，输入与对象名完全一致才能执行"
                        .to_string(),
                ),
                Some("confirm_required"),
            ),
            ApiError::BadCredentials => (
                StatusCode::UNAUTHORIZED,
                "用户名或密码错误".to_string(),
                Some("连续失败 5 次会锁定 5 分钟".to_string()),
                None,
            ),
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, m, None, None),
            ApiError::Locked { retry_after } => (
                StatusCode::TOO_MANY_REQUESTS,
                format!("尝试次数过多，请在 {retry_after} 秒后重试"),
                Some("面板是 root 入口，锁定是故意的".to_string()),
                None,
            ),
            ApiError::RateLimited {
                code,
                message,
                retry_after,
            } => {
                let mut resp = (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({
                        "error": message,
                        "code": code,
                        "retry_after": retry_after,
                    })),
                )
                    .into_response();
                if let Ok(value) = axum::http::HeaderValue::from_str(&retry_after.to_string()) {
                    resp.headers_mut()
                        .insert(axum::http::header::RETRY_AFTER, value);
                }
                return resp;
            }
            ApiError::Coded {
                status,
                code,
                message,
            } => (status, message, None, Some(code)),
            ApiError::NotFound(what) => (
                StatusCode::NOT_FOUND,
                format!("找不到 {what}"),
                None,
                Some("not_found"),
            ),
            ApiError::Internal(m) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "服务器内部错误".to_string(),
                Some(m),
                None,
            ),
            ApiError::Forbidden(m) => (StatusCode::FORBIDDEN, m, None, None),
            ApiError::Timeout => (
                StatusCode::GATEWAY_TIMEOUT,
                "处理超时（30 秒）".to_string(),
                Some("稍后重试；持续出现请查看面板日志".to_string()),
                None,
            ),
            ApiError::Busy(m) => (StatusCode::TOO_MANY_REQUESTS, m, None, None),
        };

        let mut body = json!({ "error": msg });
        if let Some(h) = hint {
            body["hint"] = json!(h);
        }
        if let Some(c) = code {
            body["code"] = json!(c);
        }
        (status, Json(body)).into_response()
    }
}

pub type ApiResult<T> = std::result::Result<T, ApiError>;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    async fn body_of(err: ApiError) -> (StatusCode, serde_json::Value) {
        let resp = err.into_response();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn confirm_required_is_400_with_code_and_hint() {
        let (status, body) = body_of(ApiError::ConfirmRequired).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["code"], "confirm_required");
        assert_eq!(body["error"], "需要逐字输入对象名确认");
        let hint = body["hint"].as_str().unwrap_or("");
        assert!(hint.contains("逐字输入对象名"), "{hint}");
        assert!(hint.contains("预演不需要"), "{hint}");
    }
}
