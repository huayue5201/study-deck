//! 从用户消息里识别文件/目录路径，变成会话级只读授权。

use std::path::PathBuf;

use studydeck_core::ScopeKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeGrant {
    pub path: PathBuf,
    pub kind: ScopeKind,
}

/// 提取文本里像路径的片段：反引号/引号包起来的，以及空白分隔的 `/...`、`~/...`。
pub fn candidate_paths(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let close = match chars[index] {
            '`' => Some('`'),
            '"' => Some('"'),
            '\'' => Some('\''),
            '“' => Some('”'),
            '‘' => Some('’'),
            _ => None,
        };
        if let Some(close) = close {
            let start = index + 1;
            let mut end = start;
            while end < chars.len() && chars[end] != close {
                end += 1;
            }
            if end < chars.len() {
                let inner: String = chars[start..end].iter().collect();
                push_candidate(&inner, &mut out);
                index = end + 1;
                continue;
            }
        }
        index += 1;
    }
    for token in text.split_whitespace() {
        push_candidate(token, &mut out);
    }
    out
}

fn push_candidate(raw: &str, out: &mut Vec<String>) {
    let value = raw
        .trim()
        .trim_matches(|ch: char| {
            matches!(
                ch,
                '`' | '"'
                    | '\''
                    | '“'
                    | '”'
                    | '‘'
                    | '’'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '<'
                    | '>'
                    | '，'
                    | '。'
                    | '、'
                    | '；'
                    | '：'
                    | '！'
                    | '？'
                    | ','
                    | ';'
                    | ':'
                    | '!'
                    | '?'
            )
        })
        .trim_start_matches("file://")
        .trim_end_matches(|ch: char| {
            matches!(ch, ')' | ']' | '}' | '>' | '。' | '，' | '；' | '：')
        });
    if value.len() < 2 || value.starts_with("//") || value.contains("://") {
        return;
    }
    if !(value.starts_with('/') || value.starts_with("~/")) {
        return;
    }
    if !out.iter().any(|item| item == value) {
        out.push(value.to_string());
    }
}

/// 把消息里出现的路径解析成授权项。文件会同时授权父目录，便于 Agent 自己翻相关文件。
pub fn scopes_for_text(text: &str) -> Vec<ScopeGrant> {
    let mut out: Vec<ScopeGrant> = Vec::new();
    for candidate in candidate_paths(text) {
        let Ok((path, kind)) = agent::tool::scope_path(&candidate) else {
            // 英文句号结尾这类情况，去掉最后一个点再试一次
            let trimmed = candidate.trim_end_matches('.');
            if trimmed != candidate {
                if let Ok((path, kind)) = agent::tool::scope_path(trimmed) {
                    push_grant(&mut out, path, kind);
                }
            }
            continue;
        };
        push_grant(&mut out, path, kind);
    }
    out
}

fn push_grant(out: &mut Vec<ScopeGrant>, path: PathBuf, kind: ScopeKind) {
    if kind == ScopeKind::File {
        if let Some(parent) = path.parent() {
            if let Ok((parent, ScopeKind::Dir)) = agent::tool::scope_path(&parent.to_string_lossy())
            {
                if !out
                    .iter()
                    .any(|grant| grant.path == parent && grant.kind == ScopeKind::Dir)
                {
                    out.push(ScopeGrant {
                        path: parent,
                        kind: ScopeKind::Dir,
                    });
                }
            }
        }
    }
    if !out
        .iter()
        .any(|grant| grant.path == path && grant.kind == kind)
    {
        out.push(ScopeGrant { path, kind });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_absolute_and_home_paths_only() {
        let paths = candidate_paths(
            "看下 `/tmp/a b.md`，还有 ~/code/x 和 https://example.com/a，以及 /usr/local/bin。",
        );
        assert!(paths.contains(&"/tmp/a b.md".to_string()));
        assert!(paths.contains(&"~/code/x".to_string()));
        assert!(paths.contains(&"/usr/local/bin".to_string()));
        assert!(!paths.iter().any(|path| path.contains("example.com")));
    }

    #[test]
    fn scopes_include_parent_of_file() {
        let root = std::env::temp_dir().join(format!(
            "studydeck-scope-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(root.join("src")).unwrap();
        let file = root.join("src/a.rs");
        std::fs::write(&file, "fn main() {}").unwrap();
        let grants = scopes_for_text(&format!("看看 {}", file.display()));
        let root = root.canonicalize().unwrap();
        let file = file.canonicalize().unwrap();
        assert!(grants
            .iter()
            .any(|grant| grant.path == root.join("src") && grant.kind == ScopeKind::Dir));
        assert!(grants
            .iter()
            .any(|grant| grant.path == file && grant.kind == ScopeKind::File));
        let _ = std::fs::remove_dir_all(root);
    }
}
