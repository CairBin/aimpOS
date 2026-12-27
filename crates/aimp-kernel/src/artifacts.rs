use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliverableFile {
    pub filename: String,
    pub task_id: String,
    pub kind: String, // "markdown" | "html" | "index"
    pub size_bytes: u64,
    pub disk_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphDeliverables {
    pub graph_id: Uuid,
    pub directory: String,
    pub files: Vec<DeliverableFile>,
}

pub fn strip_node_prefix(raw: &str) -> &str {
    let trimmed = raw.trim_start();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let tag = &rest[..end];
            if !tag.contains('\n') && tag.len() <= 64 {
                return rest[end + 1..].trim_start();
            }
        }
    }
    raw
}

/// Extracts a complete self-contained HTML document (`<!DOCTYPE html>...</html>` or
/// `<html...>...</html>`) if present in the deliverable output.
pub fn extract_html_document(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let start = lower
        .find("<!doctype html")
        .or_else(|| lower.find("<html"))?;
    let end_rel = lower[start..].rfind("</html>")?;
    let end = start + end_rel + "</html>".len();
    Some(raw[start..end].trim().to_string())
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch.to_ascii_lowercase());
        } else if ('\u{4E00}'..='\u{9FFF}').contains(&ch) {
            out.push(ch);
        } else if (ch.is_whitespace() || ch == '/' || ch == '\\') && !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    let clean = out.trim_matches('_');
    if clean.is_empty() {
        "graph".into()
    } else {
        clean.chars().take(36).collect()
    }
}

pub fn graph_deliverable_dir(root: &Path, graph_id: Uuid, title: &str) -> PathBuf {
    let short = &graph_id.simple().to_string()[..8];
    let slug = sanitize_slug(title);
    root.join(format!("{short}_{slug}"))
}

/// Persists a completed squad's deliverable to disk as readable `.md` (plus extracted `.html`
/// if it contains a complete HTML document) and updates `INDEX.md`.
pub fn archive_task_deliverable(
    root: &Path,
    graph_id: Uuid,
    graph_title: &str,
    unit_index: usize,
    task_id: &str,
    raw_output: &str,
) -> std::io::Result<Vec<DeliverableFile>> {
    let dir = graph_deliverable_dir(root, graph_id, graph_title);
    std::fs::create_dir_all(&dir)?;

    let clean_output = strip_node_prefix(raw_output);
    let safe_task = sanitize_slug(task_id);
    let prefix = format!("{:02}_{safe_task}", unit_index + 1);
    let mut written = Vec::new();

    let md_name = format!("{prefix}.md");
    let md_path = dir.join(&md_name);
    std::fs::write(&md_path, clean_output)?;
    written.push(DeliverableFile {
        filename: md_name,
        task_id: task_id.to_string(),
        kind: "markdown".into(),
        size_bytes: clean_output.len() as u64,
        disk_path: md_path.display().to_string(),
    });

    if let Some(html_doc) = extract_html_document(clean_output) {
        let html_name = format!("{prefix}.html");
        let html_path = dir.join(&html_name);
        std::fs::write(&html_path, &html_doc)?;
        written.push(DeliverableFile {
            filename: html_name,
            task_id: task_id.to_string(),
            kind: "html".into(),
            size_bytes: html_doc.len() as u64,
            disk_path: html_path.display().to_string(),
        });
    }

    refresh_index_md(&dir, graph_id, graph_title)?;
    Ok(written)
}

fn refresh_index_md(dir: &Path, graph_id: Uuid, graph_title: &str) -> std::io::Result<()> {
    let mut entries: Vec<String> = std::fs::read_dir(dir)?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if name == "INDEX.md" {
                None
            } else {
                Some(name)
            }
        })
        .collect();
    entries.sort();

    let mut md = format!(
        "# {graph_title}\n\n- Graph ID: `{graph_id}`\n- Deliverables Directory: `{}`\n\n## Archived Deliverables\n\n",
        dir.display()
    );
    for name in entries {
        md.push_str(&format!("- [{name}](./{name})\n"));
    }
    std::fs::write(dir.join("INDEX.md"), md)
}

pub fn list_graph_deliverables(root: &Path, graph_id: Uuid, graph_title: &str) -> GraphDeliverables {
    let dir = graph_deliverable_dir(root, graph_id, graph_title);
    let mut files = Vec::new();
    if let Ok(read_dir) = std::fs::read_dir(&dir) {
        for entry in read_dir.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let filename = entry.file_name().to_string_lossy().to_string();
            let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let kind = if filename == "INDEX.md" {
                "index"
            } else if filename.ends_with(".html") {
                "html"
            } else {
                "markdown"
            }
            .to_string();
            let task_id = filename
                .split_once('_')
                .map(|(_, rest)| rest.trim_end_matches(".md").trim_end_matches(".html"))
                .unwrap_or(&filename)
                .to_string();
            files.push(DeliverableFile {
                filename,
                task_id,
                kind,
                size_bytes,
                disk_path: path.display().to_string(),
            });
        }
    }
    files.sort_by(|a, b| a.filename.cmp(&b.filename));
    GraphDeliverables {
        graph_id,
        directory: dir.display().to_string(),
        files,
    }
}

pub fn read_graph_deliverable(
    root: &Path,
    graph_id: Uuid,
    graph_title: &str,
    filename: &str,
) -> std::io::Result<(String, String)> {
    if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid deliverable filename",
        ));
    }
    let path = graph_deliverable_dir(root, graph_id, graph_title).join(filename);
    let content = std::fs::read_to_string(&path)?;
    let content_type = if filename.ends_with(".html") {
        "text/html; charset=utf-8"
    } else {
        "text/markdown; charset=utf-8"
    }
    .to_string();
    Ok((content, content_type))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn archives_markdown_and_extracts_playable_html_with_index() {
        let tmp = TempDir::new().unwrap();
        let gid = Uuid::new_v4();
        let output = "[local-node-1] # Final Game\n```html\n<!DOCTYPE html><html><body>OK</body></html>\n```";
        let files = archive_task_deliverable(tmp.path(), gid, "Pixel Town", 3, "final_delivery", output)
            .unwrap();
        assert_eq!(files.len(), 2);
        assert!(files.iter().any(|f| f.filename == "04_final_delivery.md"));
        assert!(files.iter().any(|f| f.filename == "04_final_delivery.html"));

        let listed = list_graph_deliverables(tmp.path(), gid, "Pixel Town");
        assert!(listed.files.iter().any(|f| f.filename == "INDEX.md"));
        let (html, ct) = read_graph_deliverable(tmp.path(), gid, "Pixel Town", "04_final_delivery.html").unwrap();
        assert!(ct.starts_with("text/html"));
        assert_eq!(html, "<!DOCTYPE html><html><body>OK</body></html>");
    }
}
