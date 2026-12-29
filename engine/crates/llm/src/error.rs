pub(crate) const MAX_ERROR_BYTES: usize = 64 * 1024;

pub(crate) fn preview(text: &str) -> String {
    text.chars().take(500).collect()
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The endpoint answered with an error status. `message` is the endpoint's own text.
    #[error("{}", http_text(*.status, .message))]
    Http { status: u16, message: String },
    /// HTTP 429. `retry_after` is the endpoint's own hint in seconds, when it gave one.
    #[error("{}", rate_limit_text(.retry_after, .message))]
    RateLimited {
        retry_after: Option<u64>,
        message: String,
    },
    /// The request never got an answer (connect, TLS, timeout, broken stream).
    #[error("transport: {0}")]
    Transport(String),
    /// An error the endpoint reported inside a stream or a 200 body.
    #[error("endpoint: {0}")]
    Endpoint(String),
    /// The answer is not what the protocol promises.
    #[error("unreadable reply: {0}")]
    Decode(String),
    /// This protocol cannot do that (speech and embeddings on the messages protocol).
    #[error("{0} is not supported on this protocol")]
    Unsupported(&'static str),
    /// A forced tool choice on an endpoint that must not get one. The caller asks for the
    /// tool in its text and keeps `Auto`.
    #[error("a forced tool choice is not allowed on this endpoint")]
    ForcedToolNotAllowed,
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("keychain: {0}")]
    Keychain(String),
}

fn rate_limit_text(retry_after: &Option<u64>, message: &str) -> String {
    let mut s = "HTTP 429".to_owned();
    if let Some(n) = retry_after {
        s.push_str(&format!(" (retry after {n} s)"));
    }
    if !message.is_empty() {
        s.push_str(": ");
        s.push_str(message);
    }
    s
}

fn http_text(status: u16, message: &str) -> String {
    if message.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {message}")
    }
}

impl Error {
    /// An otherwise valid turn with an image was rejected. Some gateways
    /// only report a generic client error for an unsupported image.
    pub fn rejects_image(&self) -> bool {
        matches!(
            self,
            Self::Http {
                status: 400 | 413 | 415 | 422,
                ..
            }
        )
    }

    /// Distinguish capability failures from authentication, quota and bad files.
    pub fn rejects_document(&self) -> bool {
        let message = match self {
            Self::Http {
                status: 400 | 415 | 422,
                message,
            }
            | Self::Endpoint(message) => message.to_lowercase(),
            _ => return false,
        };
        if [
            "malformed",
            "corrupt",
            "damaged",
            "encrypted",
            "password",
            "too large",
            "invalid pdf",
            "损坏",
            "加密",
        ]
        .iter()
        .any(|s| message.contains(s))
        {
            return false;
        }
        ["file", "document", "pdf", "文件", "文档"]
            .iter()
            .any(|s| message.contains(s))
            && [
                "not support",
                "unsupported",
                "not allowed",
                "not permitted",
                "unknown type",
                "invalid value: 'file'",
                "invalid value: 'input_file'",
                "only support",
                "不支持",
            ]
            .iter()
            .any(|s| message.contains(s))
    }

    /// Whether another attempt can help: rate limits, server errors, network failures.
    pub fn retryable(&self) -> bool {
        match self {
            Error::Http { status, .. } => matches!(status, 408 | 500..=599),
            // A limit that lasts minutes is the user's to wait out, not this call's.
            Error::RateLimited { retry_after, .. } => retry_after.is_none_or(|n| n <= 10),
            Error::Transport(_) => true,
            _ => false,
        }
    }

    /// Map a non-success reply. Both OpenAI-style and Anthropic-style bodies carry the
    /// text at `error.message`; anything else is shown as received, truncated.
    pub fn from_status(status: u16, body: &[u8], retry_after: Option<u64>) -> Self {
        let text = String::from_utf8_lossy(&body[..body.len().min(MAX_ERROR_BYTES)]);
        let message = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .or_else(|| v.get("message"))
                    .and_then(|m| m.as_str().map(preview))
            })
            .unwrap_or_else(|| preview(&text));
        if status == 429 {
            return Error::RateLimited {
                retry_after,
                message,
            };
        }
        Error::Http { status, message }
    }
}
