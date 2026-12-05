//! 服务端工具：默认只有 clock；会话绑定项目根目录或用户指定文件时，开放只读文件工具。
//!
//! 文件工具只允许在本次会话的 project root 内，或用户本轮显式指定的文件上工作。
//! 所有路径先 canonicalize，再检查仍在 root 下或等于指定文件，避免 `..` 和 symlink 逃逸。

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use studydeck_core::ScopeKind;

use super::provider::ToolSpec;

const MAX_READ_BYTES: u64 = 512 * 1024;
const MAX_READ_LINES: usize = 400;
const MAX_LIST_ENTRIES: usize = 200;
const MAX_SEARCH_FILES: usize = 2000;
const MAX_SEARCH_BYTES: u64 = 256 * 1024;
const MAX_SEARCH_HITS: usize = 50;
const SKIP_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    "dist",
    "build",
    "vendor",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
];

#[derive(Debug, Clone, Default)]
pub struct ToolContext {
    roots: Vec<PathBuf>,
    files: Vec<PathBuf>,
}

impl ToolContext {
    /// `roots` 必须存在、是目录，并且不能是 `/` 或用户 home 根目录。
    /// `files` 是用户显式授权或指定的文件，只容许只读访问这些路径。
    pub fn new(roots: Vec<PathBuf>, files: Vec<PathBuf>) -> Self {
        let mut seen_roots = HashSet::new();
        let roots = roots
            .into_iter()
            .filter_map(|path| canonical_root(&path))
            .filter(|path| seen_roots.insert(path.clone()))
            .collect();
        let mut seen_files = HashSet::new();
        let files = files
            .into_iter()
            .filter_map(|path| path.canonicalize().ok())
            .filter(|path| path.is_file())
            .filter(|path| seen_files.insert(path.clone()))
            .collect();
        Self { roots, files }
    }

    pub fn enabled(&self) -> bool {
        !self.roots.is_empty() || !self.files.is_empty()
    }

    /// 只有存在可访问目录时才开放目录列举/搜索。
    pub fn dir_enabled(&self) -> bool {
        !self.roots.is_empty()
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    fn root_for(&self, path: &Path) -> Option<&Path> {
        self.roots
            .iter()
            .find(|root| path.starts_with(root))
            .map(PathBuf::as_path)
    }

    fn resolve(&self, value: &str) -> Result<PathBuf> {
        let candidate = Path::new(value);
        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            self.roots
                .first()
                .context("当前会话没有可访问目录；请使用绝对路径")?
                .join(candidate)
        };
        let path = joined
            .canonicalize()
            .with_context(|| format!("路径不存在或无法访问：{value}"))?;
        let root = self.root_for(&path);
        let attached = self.files.iter().any(|file| file == &path);
        if root.is_none() && !attached {
            bail!("路径不在本会话已授权的范围内：{value}");
        }
        let sensitive_root = root.unwrap_or(Path::new("/"));
        if is_sensitive(&path, sensitive_root) {
            bail!("拒绝读取敏感文件：{value}");
        }
        Ok(path)
    }

    fn relative(&self, path: &Path) -> String {
        self.root_for(path)
            .and_then(|root| path.strip_prefix(root).ok())
            .unwrap_or(path)
            .display()
            .to_string()
    }
}

fn canonical_root(path: &Path) -> Option<PathBuf> {
    let path = path.canonicalize().ok()?;
    if !path.is_dir() || path == Path::new("/") {
        return None;
    }
    if let Ok(home) = std::env::var("HOME") {
        if path == Path::new(&home) {
            return None;
        }
    }
    Some(path)
}

fn expand_home(value: &str) -> String {
    if value == "~" {
        std::env::var("HOME").unwrap_or_else(|_| value.to_string())
    } else if let Some(rest) = value.strip_prefix("~/") {
        format!("{}/{}", std::env::var("HOME").unwrap_or_default(), rest)
    } else {
        value.to_string()
    }
}

/// 校验用户粘贴或聊天里出现的路径：展开 `~`，要求绝对路径、存在、不是根目录/home、非敏感。
/// 返回路径与它是文件还是目录。
pub fn scope_path(value: &str) -> Result<(PathBuf, ScopeKind)> {
    let value = value.trim();
    if value.is_empty() {
        bail!("路径不能为空");
    }
    let path = PathBuf::from(expand_home(value));
    if !path.is_absolute() {
        bail!("请使用绝对路径：{value}");
    }
    let path = path
        .canonicalize()
        .with_context(|| format!("路径不存在或无法访问：{value}"))?;
    if path == Path::new("/") {
        bail!("不能授权根目录");
    }
    if let Ok(home) = std::env::var("HOME") {
        if path == Path::new(&home) {
            bail!("不能直接授权整个 home 目录，请指定具体文件或项目目录");
        }
    }
    if is_sensitive(&path, Path::new("/")) {
        bail!("拒绝敏感路径：{value}");
    }
    if path.is_dir() {
        Ok((path, ScopeKind::Dir))
    } else if path.is_file() {
        Ok((path, ScopeKind::File))
    } else {
        bail!("不是文件或目录：{value}")
    }
}

/// 校验用户粘贴的文件地址：展开 `~`，要求绝对路径、存在、是文件且不是敏感文件。
pub fn attachment_path(value: &str) -> Result<PathBuf> {
    let value = value.trim();
    if value.is_empty() {
        bail!("文件路径不能为空");
    }
    let path = PathBuf::from(expand_home(value));
    if !path.is_absolute() {
        bail!("请使用绝对路径：{value}");
    }
    let path = path
        .canonicalize()
        .with_context(|| format!("路径不存在或无法访问：{value}"))?;
    if !path.is_file() {
        bail!("不是文件：{value}");
    }
    if is_sensitive(&path, Path::new("/")) {
        bail!("拒绝读取敏感文件：{value}");
    }
    Ok(path)
}

fn is_sensitive(path: &Path, root: &Path) -> bool {
    let relative = path.strip_prefix(root).unwrap_or(path);
    for component in relative.components() {
        let name = component.as_os_str().to_string_lossy().to_lowercase();
        if matches!(
            name.as_str(),
            ".env"
                | ".ssh"
                | ".aws"
                | ".gnupg"
                | "secret.key"
                | "id_rsa"
                | "id_ed25519"
                | "credentials"
                | ".npmrc"
                | ".pypirc"
                | "secrets.json"
        ) {
            return true;
        }
        if name.starts_with(".env.") {
            return true;
        }
    }
    matches!(
        path.extension()
            .and_then(|value| value.to_str())
            .unwrap_or("")
            .to_lowercase()
            .as_str(),
        "pem" | "key" | "p12" | "pfx"
    )
}

fn is_skipped_dir(name: &str) -> bool {
    SKIP_DIRS.iter().any(|dir| name.eq_ignore_ascii_case(dir))
}

fn line_arg(args: &Value, key: &str, default: usize, max: usize) -> usize {
    args.get(key)
        .and_then(Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(default)
        .clamp(1, max)
}

pub fn specs(file_tools: bool, dir_tools: bool) -> Vec<ToolSpec> {
    let mut out = vec![ToolSpec {
        name: "clock".into(),
        description: "返回当前本地时间。用于需要「今天/现在」的语境。".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "timezone": { "type": "string", "description": "IANA 时区名，缺省为本地时区" }
            },
            "required": []
        }),
    }];
    if file_tools {
        out.push(ToolSpec {
            name: "read_file".into(),
            description: "只读读取文本文件，返回带行号的内容。项目内用相对路径；用户指定的文件用绝对路径。".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "项目内相对路径，或用户指定的绝对路径" },
                    "start_line": { "type": "integer", "description": "起始行，从 1 开始" },
                    "max_lines": { "type": "integer", "description": "最多读取行数，默认 200" }
                },
                "required": ["path"]
            }),
        });
    }
    if dir_tools {
        out.push(ToolSpec {
            name: "list_dir".into(),
            description: "列出项目内某个目录的一层内容；不递归。".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "相对项目根目录，默认 ." }
                },
                "required": []
            }),
        });
        out.push(ToolSpec {
            name: "search_text".into(),
            description: "在项目内只读搜索文本，返回 path:line 命中。适用于找定义、调用点。".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "要搜索的文本" },
                    "glob": { "type": "string", "description": "可选文件名过滤，如 .rs 或 *.ts" },
                    "max_results": { "type": "integer", "description": "最多命中数，默认 50" }
                },
                "required": ["query"]
            }),
        });
    }
    out
}

pub async fn execute(name: &str, args: &Value, ctx: &ToolContext) -> Result<String> {
    match name {
        "clock" => Ok(chrono::Local::now()
            .format("%Y-%m-%d %H:%M:%S %:z")
            .to_string()),
        "read_file" => read_file(args, ctx),
        "list_dir" => list_dir(args, ctx),
        "search_text" => search_text(args, ctx),
        other => Ok(format!("未知工具：{other}")),
    }
}

fn read_file(args: &Value, ctx: &ToolContext) -> Result<String> {
    let path = args
        .get("path")
        .and_then(Value::as_str)
        .context("read_file 缺少 path")?;
    let path = ctx.resolve(path)?;
    if !path.is_file() {
        bail!("不是文件：{}", path.display());
    }
    let size = std::fs::metadata(&path)?.len();
    if size > MAX_READ_BYTES {
        bail!(
            "文件过大（{} KB），请用 start_line/max_lines 读取片段",
            size / 1024
        );
    }
    let bytes = std::fs::read(&path)?;
    if bytes.contains(&0) {
        bail!("二进制文件不支持读取");
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    let start = line_arg(args, "start_line", 1, total.max(1));
    let max = line_arg(args, "max_lines", 200, MAX_READ_LINES);
    let end = (start + max - 1).min(total.max(1));
    let body = if total == 0 {
        "(empty file)".to_string()
    } else {
        lines[start - 1..end]
            .iter()
            .enumerate()
            .map(|(index, line)| format!("{:>6} | {}", start + index, line))
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(format!(
        "{}\nlines {}-{} of {}\n{}",
        ctx.relative(&path),
        start,
        end,
        total,
        body
    ))
}

fn list_dir(args: &Value, ctx: &ToolContext) -> Result<String> {
    let raw = args.get("path").and_then(Value::as_str).unwrap_or(".");
    let path = ctx.resolve(raw)?;
    if !path.is_dir() {
        bail!("不是目录：{raw}");
    }
    let sensitive_root = ctx.root_for(&path).unwrap_or(Path::new("/"));
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&path)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if is_sensitive(&entry.path(), sensitive_root) || is_skipped_dir(&name) {
            continue;
        }
        let is_dir = entry.file_type()?.is_dir();
        entries.push((!is_dir, name, is_dir));
        if entries.len() >= MAX_LIST_ENTRIES {
            break;
        }
    }
    entries.sort();
    let body = entries
        .into_iter()
        .map(|(_, name, is_dir)| if is_dir { format!("{name}/") } else { name })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(format!(
        "{}\n{}",
        ctx.relative(&path),
        if body.is_empty() { "(empty)" } else { &body }
    ))
}

fn search_text(args: &Value, ctx: &ToolContext) -> Result<String> {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .context("search_text 缺少 query")?;
    let needle = query.to_lowercase();
    let glob = args
        .get("glob")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .trim_start_matches('*')
        .to_lowercase();
    let max = line_arg(args, "max_results", 50, MAX_SEARCH_HITS);
    // 多个授权目录可能互相包含，只遍历最外层，避免重复命中。
    let mut roots: Vec<PathBuf> = ctx.roots().to_vec();
    roots.sort_by_key(|path| path.components().count());
    let mut top: Vec<PathBuf> = Vec::new();
    for root in roots {
        if !top.iter().any(|outer| root.starts_with(outer)) {
            top.push(root);
        }
    }
    let mut hits = Vec::new();
    let mut files = 0usize;
    let mut seen = HashSet::new();

    for root in top {
        let mut stack = vec![(root.clone(), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if depth > 8 || files >= MAX_SEARCH_FILES || hits.len() >= max {
                break;
            }
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                if files >= MAX_SEARCH_FILES || hits.len() >= max {
                    break;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                let path = entry.path();
                if is_sensitive(&path, &root) || is_skipped_dir(&name) {
                    continue;
                }
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                // 不跟随符号链接：既能读到项目外的文件，也会让遍历成环
                if file_type.is_symlink() {
                    continue;
                }
                if file_type.is_dir() {
                    stack.push((path, depth + 1));
                    continue;
                }
                if !glob.is_empty() && !name.to_lowercase().ends_with(&glob) {
                    continue;
                }
                if std::fs::metadata(&path)
                    .map(|m| m.len() > MAX_SEARCH_BYTES)
                    .unwrap_or(true)
                {
                    continue;
                }
                if !seen.insert(path.clone()) {
                    continue;
                }
                files += 1;
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                if bytes.contains(&0) {
                    continue;
                }
                let text = String::from_utf8_lossy(&bytes);
                for (index, line) in text.lines().enumerate() {
                    if line.to_lowercase().contains(&needle) {
                        let snippet: String = line.trim().chars().take(200).collect();
                        hits.push(format!(
                            "{}:{}: {}",
                            path.strip_prefix(&root).unwrap_or(&path).display(),
                            index + 1,
                            snippet
                        ));
                        if hits.len() >= max {
                            break;
                        }
                    }
                }
            }
        }
        if hits.len() >= max || files >= MAX_SEARCH_FILES {
            break;
        }
    }

    if hits.is_empty() {
        return Ok(format!("没有找到：{query}"));
    }
    Ok(hits.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_project() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "studydeck-tools-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/a.rs"),
            "fn main() {\n    println!(\"hi\");\n}\n",
        )
        .unwrap();
        std::fs::write(root.join(".env"), "SECRET=1\n").unwrap();
        root
    }

    #[tokio::test]
    async fn read_list_search_and_guard() {
        let root = temp_project();
        let ctx = ToolContext::new(vec![root.clone()], Vec::new());
        assert!(ctx.enabled());
        let text = execute("read_file", &json!({"path":"src/a.rs"}), &ctx)
            .await
            .unwrap();
        assert!(text.contains("fn main"));
        assert!(text.contains("    1 |"));
        assert!(execute("read_file", &json!({"path":".env"}), &ctx)
            .await
            .is_err());
        assert!(execute("read_file", &json!({"path":"../outside"}), &ctx)
            .await
            .is_err());
        let list = execute("list_dir", &json!({}), &ctx).await.unwrap();
        assert!(list.contains("src/"));
        assert!(!list.contains(".env"));
        let hits = execute("search_text", &json!({"query":"println"}), &ctx)
            .await
            .unwrap();
        assert!(hits.contains("src/a.rs:2"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn no_root_disables_file_tools() {
        let ctx = ToolContext::new(Vec::new(), Vec::new());
        assert!(!ctx.enabled());
        assert_eq!(specs(false, false).len(), 1);
        assert_eq!(specs(true, true).len(), 4);
    }

    #[tokio::test]
    async fn attached_file_is_readable_without_project_root() {
        let root = temp_project();
        let outside = std::env::temp_dir().join(format!(
            "studydeck-attached-{}-{}.md",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::write(&outside, "第一行\n第二行\n").unwrap();
        let ctx = ToolContext::new(Vec::new(), vec![outside.clone()]);
        assert!(ctx.enabled());
        assert!(!ctx.dir_enabled());
        assert_eq!(specs(true, false).len(), 2);

        let text = execute(
            "read_file",
            &json!({"path": outside.to_string_lossy()}),
            &ctx,
        )
        .await
        .unwrap();
        assert!(text.contains("第一行"));
        assert!(execute(
            "read_file",
            &json!({"path": root.join("src/a.rs").to_string_lossy()}),
            &ctx
        )
        .await
        .is_err());
        assert!(execute("read_file", &json!({"path": "note.md"}), &ctx)
            .await
            .is_err());

        let _ = std::fs::remove_file(outside);
        let _ = std::fs::remove_dir_all(root);
    }
}
