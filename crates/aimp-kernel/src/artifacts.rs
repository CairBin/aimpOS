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
    let dir = root.join(format!("{}_{slug}", graph_id.simple()));
    // Old installations used an eight-character prefix. Only reuse a directory
    // when its index identifies this exact graph, even for client-chosen UUIDs.
    if !dir.exists() {
        let legacy = root.join(format!("{short}_{slug}"));
        if std::fs::read_to_string(legacy.join("INDEX.md")).is_ok_and(|index| {
            index.lines().nth(2) == Some(&format!("- Graph ID: `{graph_id}`"))
        }) {
            return legacy;
        }
    }
    dir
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

/// Computes standard IEEE 802.3 CRC-32 checksum (used by PKZIP 2.0 headers).
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

fn sanitize_zip_entry_path(raw: &str) -> Option<String> {
    let normalized = raw.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in normalized.split('/') {
        let s = seg.trim();
        if s.is_empty() || s == "." || s == ".." {
            continue;
        }
        parts.push(s);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// Builds a standard PKZIP 2.0 archive (Store method, IEEE CRC-32, UTF-8 filename flag `0x0800`)
/// with zero external crate dependencies so Windows Explorer, macOS, and Linux `unzip` extract
/// both ASCII and Chinese filenames cleanly.
pub fn build_zip_archive(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central_dir = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut count: u16 = 0;

    for (raw_path, data) in entries {
        let Some(clean_path) = sanitize_zip_entry_path(raw_path) else {
            continue;
        };
        if !seen.insert(clean_path.clone()) {
            continue;
        }
        if count == u16::MAX {
            break;
        }
        let name_bytes = clean_path.as_bytes();
        let Ok(name_len) = u16::try_from(name_bytes.len()) else {
            continue;
        };
        let Ok(data_len) = u32::try_from(data.len()) else {
            continue;
        };
        let Ok(local_offset) = u32::try_from(out.len()) else {
            break;
        };
        let crc = crc32_ieee(data);
        let flags: u16 = 0x0800; // UTF-8 filename encoding

        // Local File Header (30 bytes + filename + data)
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // compression: Store
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0x5821u16.to_le_bytes()); // mod date (2024-01-01)
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central Directory File Header (46 bytes + filename)
        central_dir.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central_dir.extend_from_slice(&flags.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // compression: Store
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central_dir.extend_from_slice(&0x5821u16.to_le_bytes()); // mod date
        central_dir.extend_from_slice(&crc.to_le_bytes());
        central_dir.extend_from_slice(&data_len.to_le_bytes());
        central_dir.extend_from_slice(&data_len.to_le_bytes());
        central_dir.extend_from_slice(&name_len.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // disk number
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central_dir.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central_dir.extend_from_slice(&local_offset.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);

        count += 1;
    }

    let cd_offset = out.len() as u32;
    let cd_size = central_dir.len() as u32;
    out.extend_from_slice(&central_dir);

    // End of Central Directory Record (22 bytes)
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len

    out
}

/// Reads and verifies a PKZIP 2.0 Store archive produced by `build_zip_archive`, validating
/// End-of-Central-Directory, Local File Headers, entry names, and IEEE CRC-32 checksums.
pub fn read_zip_archive(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    if bytes.len() < 22 {
        return Err("archive too small to be a valid ZIP".into());
    }
    // Locate EOCD signature 0x06054b50 from the tail (allows up to 64 KiB comment)
    let search_start = bytes.len().saturating_sub(22 + 65_535);
    let eocd_pos = (search_start..=bytes.len() - 22)
        .rev()
        .find(|&i| bytes[i..i + 4] == 0x0605_4b50u32.to_le_bytes())
        .ok_or_else(|| "ZIP End-of-Central-Directory signature not found".to_string())?;

    let read_u16 = |pos: usize| -> Result<u16, String> {
        let slice = bytes
            .get(pos..pos + 2)
            .ok_or_else(|| "unexpected EOF reading u16".to_string())?;
        Ok(u16::from_le_bytes([slice[0], slice[1]]))
    };
    let read_u32 = |pos: usize| -> Result<u32, String> {
        let slice = bytes
            .get(pos..pos + 4)
            .ok_or_else(|| "unexpected EOF reading u32".to_string())?;
        Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    };

    let entry_count = usize::from(read_u16(eocd_pos + 10)?);
    let cd_size = read_u32(eocd_pos + 12)? as usize;
    let cd_offset = read_u32(eocd_pos + 16)? as usize;
    if read_u16(eocd_pos + 4)? != 0
        || read_u16(eocd_pos + 6)? != 0
        || usize::from(read_u16(eocd_pos + 8)?) != entry_count
        || eocd_pos + 22 + usize::from(read_u16(eocd_pos + 20)?) != bytes.len()
        || cd_offset.checked_add(cd_size) != Some(eocd_pos)
    {
        return Err("ZIP central directory extends past EOCD".into());
    }

    let mut pos = cd_offset;
    let mut next_local = 0;
    let mut names = std::collections::HashSet::new();
    let mut entries = Vec::with_capacity(entry_count);
    for _ in 0..entry_count {
        if read_u32(pos)? != 0x0201_4b50 {
            return Err("invalid ZIP central directory entry signature".into());
        }
        let method = read_u16(pos + 10)?;
        if method != 0 {
            return Err(format!(
                "unsupported ZIP compression method {method} (only Store=0 supported)"
            ));
        }
        let expected_crc = read_u32(pos + 16)?;
        let comp_size = read_u32(pos + 20)? as usize;
        let uncomp_size = read_u32(pos + 24)? as usize;
        if comp_size != uncomp_size {
            return Err("ZIP Store entry compressed/uncompressed size mismatch".into());
        }
        let name_len = usize::from(read_u16(pos + 28)?);
        let extra_len = usize::from(read_u16(pos + 30)?);
        let comment_len = usize::from(read_u16(pos + 32)?);
        let local_offset = read_u32(pos + 42)? as usize;

        let name_start = pos + 46;
        let name_end = name_start + name_len;
        let raw_name = std::str::from_utf8(
            bytes
                .get(name_start..name_end)
                .ok_or_else(|| "truncated ZIP entry name".to_string())?,
        )
        .map_err(|_| "invalid UTF-8 ZIP entry name".to_string())?;
        let clean_name = sanitize_zip_entry_path(raw_name)
            .ok_or_else(|| format!("unsafe ZIP entry path: {raw_name}"))?;

        // Parse local file header and verify payload + CRC-32
        if read_u32(local_offset)? != 0x0403_4b50 {
            return Err(format!("invalid local file header for {clean_name}"));
        }
        let local_name_len = usize::from(read_u16(local_offset + 26)?);
        let local_extra_len = usize::from(read_u16(local_offset + 28)?);
        if clean_name != raw_name
            || !names.insert(raw_name)
            || local_offset != next_local
            || local_name_len != name_len
            || bytes.get(local_offset + 30..local_offset + 30 + local_name_len)
                != Some(raw_name.as_bytes())
            || read_u16(local_offset + 6)? != read_u16(pos + 8)?
            || read_u16(local_offset + 8)? != method
            || read_u32(local_offset + 14)? != expected_crc
            || read_u32(local_offset + 18)? as usize != comp_size
            || read_u32(local_offset + 22)? as usize != uncomp_size
        {
            return Err("inconsistent or duplicate ZIP entry".into());
        }
        let data_start = local_offset + 30 + local_name_len + local_extra_len;
        let data_end = data_start
            .checked_add(uncomp_size)
            .ok_or_else(|| "ZIP entry size overflow".to_string())?;
        if data_end > cd_offset {
            return Err("ZIP entry overlaps central directory".into());
        }
        next_local = data_end;
        let payload = bytes
            .get(data_start..data_end)
            .ok_or_else(|| format!("truncated ZIP entry data for {clean_name}"))?;
        let actual_crc = crc32_ieee(payload);
        if actual_crc != expected_crc {
            return Err(format!(
                "CRC-32 mismatch for {clean_name}: expected {expected_crc:#010x}, got {actual_crc:#010x}"
            ));
        }

        entries.push((clean_name, payload.to_vec()));
        pos = name_end + extra_len + comment_len;
    }

    if pos != eocd_pos || next_local != cd_offset {
        return Err("unaccounted ZIP data".into());
    }
    Ok(entries)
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

    #[test]
    fn builds_valid_utf8_zip_archive_with_crc32() {
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
        let zip = build_zip_archive(&[
            ("src/main.rs".into(), b"fn main() {}\n".to_vec()),
            ("文档/说明.md".into(), "# 中文文档\n".as_bytes().to_vec()),
            ("assets/icon.bin".into(), vec![0x89, 0x50, 0x4E, 0x47, 0x00, 0xFF]),
        ]);
        assert!(zip.starts_with(&[0x50, 0x4B, 0x03, 0x04]));
        // EOCD signature near end
        let eocd_pos = zip.len() - 22;
        assert_eq!(&zip[eocd_pos..eocd_pos + 4], &[0x50, 0x4B, 0x05, 0x06]);
        let total_entries = u16::from_le_bytes([zip[eocd_pos + 10], zip[eocd_pos + 11]]);
        assert_eq!(total_entries, 3);

        let decoded = read_zip_archive(&zip).unwrap();
        assert_eq!(decoded.len(), 3);
        assert_eq!(decoded[0].0, "src/main.rs");
        assert_eq!(decoded[0].1, b"fn main() {}\n");
        assert_eq!(decoded[1].0, "文档/说明.md");
        assert_eq!(decoded[2].1, vec![0x89, 0x50, 0x4E, 0x47, 0x00, 0xFF]);

        // Flip 1 byte in payload -> CRC-32 verification must fail
        let mut corrupted = zip.clone();
        corrupted[45] ^= 0xFF;
        assert!(read_zip_archive(&corrupted).is_err());
    }
}
