use sha2::{Digest, Sha256};

use crate::config::{ToolNamePolicy, UpstreamConfig};

use super::error::{ProxyError, Result};

#[doc = "Separator between an upstream prefix and the original MCP name."]
pub const SEPARATOR: &str = "__";

#[doc = "Maximum length for MCP tool and prompt names."]
pub const MAX_NAME_LENGTH: usize = 128;

#[doc = "Build the exposed name for an upstream item."]
pub fn expose(upstream_id: &str, upstream: &UpstreamConfig, original_name: &str) -> Result<String> {
    let prefix = upstream.effective_prefix(upstream_id);
    let qualified = qualify(prefix, original_name);
    if qualified.chars().count() <= MAX_NAME_LENGTH {
        return Ok(qualified);
    }

    match upstream.tool_name_too_long {
        ToolNamePolicy::Error => Err(ProxyError::NameTooLong {
            name: qualified,
            max: MAX_NAME_LENGTH,
        }),
        ToolNamePolicy::Truncate => Ok(truncate_with_hash(&qualified, MAX_NAME_LENGTH)),
    }
}

#[doc = "Qualify an original name with an upstream prefix."]
pub fn qualify(prefix: &str, original_name: &str) -> String {
    format!("{prefix}{SEPARATOR}{original_name}")
}

#[doc = "Split a qualified exposed name into prefix and original name."]
pub fn split_qualified(name: &str) -> Option<(&str, &str)> {
    name.split_once(SEPARATOR)
}

#[doc = "Truncate a name to the limit while preserving a stable hash suffix."]
pub fn truncate_with_hash(name: &str, max_len: usize) -> String {
    let suffix = short_hash(name);
    let tail = format!("{SEPARATOR}{suffix}");
    let tail_len = tail.chars().count();
    if max_len <= tail_len {
        return suffix.chars().take(max_len).collect();
    }

    let head_len = max_len - tail_len;
    let head: String = name.chars().take(head_len).collect();
    format!("{head}{tail}")
}

#[doc = "Return a stable 8-character hexadecimal hash for a name."]
pub fn short_hash(name: &str) -> String {
    let digest = Sha256::digest(name.as_bytes());
    let mut output = String::with_capacity(8);
    for byte in digest.iter().take(4) {
        use std::fmt::Write as _;
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}

#[doc = "Return whether a name uses the conservative MCP identifier character set."]
pub fn is_identifier(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.' | ':')
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ToolNamePolicy, UpstreamConfig};

    #[test]
    fn qualifies_name() {
        assert_eq!(qualify("alpha", "search"), "alpha__search");
    }

    #[test]
    fn exposes_with_prefix() {
        let config = UpstreamConfig {
            tool_prefix: Some("docs".to_string()),
            ..UpstreamConfig::default()
        };
        let name = expose("alpha", &config, "search").expect("name");
        assert_eq!(name, "docs__search");
    }

    #[test]
    fn truncates_long_name() {
        let config = UpstreamConfig {
            tool_name_too_long: ToolNamePolicy::Truncate,
            ..UpstreamConfig::default()
        };
        let original = "a".repeat(200);
        let name = expose("srv", &config, &original).expect("name");
        assert!(name.chars().count() <= MAX_NAME_LENGTH);
        assert!(name.contains("__"));
    }

    #[test]
    fn rejects_long_name() {
        let config = UpstreamConfig {
            tool_name_too_long: ToolNamePolicy::Error,
            ..UpstreamConfig::default()
        };
        let original = "a".repeat(200);
        let error = expose("srv", &config, &original).expect_err("must fail");
        assert!(matches!(error, ProxyError::NameTooLong { .. }));
    }
}
