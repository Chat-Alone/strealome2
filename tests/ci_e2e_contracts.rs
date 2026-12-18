use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

fn repo_path(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn read_repo_file(rel: &str) -> String {
    let path = repo_path(rel);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

fn extract_live777_images(src: &str) -> Vec<String> {
    let prefix = "ghcr.io/binbat/live777-server:";
    let mut images = Vec::new();
    let mut offset = 0;
    while let Some(rel_idx) = src[offset..].find(prefix) {
        let start = offset + rel_idx;
        let rest = &src[start..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '}' | '"' | '\'' | ','))
            .unwrap_or(rest.len());
        images.push(rest[..end].to_string());
        offset = start + end;
    }
    images
}

fn extract_yaml_run_blocks(yaml: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let lines: Vec<&str> = yaml.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let indent = line.len() - line.trim_start_matches(' ').len();
        let trimmed = line.trim_start_matches(' ');
        let (key_indent, after_dash) = if let Some(rest) = trimmed.strip_prefix("- ") {
            let extra = rest.len() - rest.trim_start_matches(' ').len();
            (indent + 2 + extra, rest.trim_start_matches(' '))
        } else {
            (indent, trimmed)
        };

        if let Some(after_run) = after_dash.strip_prefix("run:") {
            let inline = after_run.trim();
            if inline.is_empty() || inline.starts_with('|') || inline.starts_with('>') {
                let mut block = String::new();
                i += 1;
                while i < lines.len() {
                    let next = lines[i];
                    if next.trim().is_empty() {
                        block.push('\n');
                        i += 1;
                        continue;
                    }
                    let next_indent = next.len() - next.trim_start_matches(' ').len();
                    if next_indent <= key_indent {
                        break;
                    }
                    block.push_str(next.trim_start());
                    block.push('\n');
                    i += 1;
                }
                blocks.push(block);
                continue;
            } else {
                blocks.push(inline.to_string());
            }
        }
        i += 1;
    }

    blocks
}

#[test]
fn test_ci_workflow_replaces_legacy_and_wires_acr_and_e2e() {
    assert!(
        !repo_path(".github/workflows/ci-cd.yml").exists(),
        ".github/workflows/ci-cd.yml must be deleted"
    );

    let ci = read_repo_file(".github/workflows/ci.yml");

    for required in [
        "rust-test",
        "e2e",
        "docker-acr",
        "needs: [rust-test]",
        "needs: [rust-test, e2e]",
        "E2E_REQUIRE_LIVEION",
        "push_image",
        "ALIYUN_ACR_ADDR_PREFIX",
        "STREALOME_2_ALIYUN_ACR_REPO_NAME",
        "ALIYUN_ACR_USERNAME",
        "ALIYUN_ACR_PASSWORD",
        "tr '[:upper:]' '[:lower:]'",
    ] {
        assert!(
            ci.contains(required),
            ".github/workflows/ci.yml must contain `{required}`"
        );
    }

    assert!(
        !ci.contains("actions-rs/toolchain"),
        ".github/workflows/ci.yml must not use deprecated actions-rs/toolchain"
    );

    let run_blocks = extract_yaml_run_blocks(&ci);
    assert!(
        !run_blocks.is_empty(),
        ".github/workflows/ci.yml must contain run: steps"
    );
    for block in &run_blocks {
        let mut rest = block.as_str();
        while let Some(open) = rest.find("${{") {
            let after_open = &rest[open + 3..];
            let expr = match after_open.find("}}") {
                Some(close) => &after_open[..close],
                None => after_open,
            };
            assert!(
                !expr.contains("secrets."),
                "ci.yml run: block must not interpolate GitHub secrets directly in shell script: ${{{{ {expr} }}}}"
            );
            rest = &after_open[expr.len()..];
        }
        assert!(
            !block.contains("secrets."),
            "ci.yml run: block must not reference secrets.* directly:\n{block}"
        );
    }

    let compose = read_repo_file("deploy/docker-compose.yml");
    let ci_images = extract_live777_images(&ci);
    let compose_images = extract_live777_images(&compose);
    assert!(
        !ci_images.is_empty(),
        ".github/workflows/ci.yml must pin a ghcr.io/binbat/live777-server:<tag> image"
    );
    assert!(
        !compose_images.is_empty(),
        "deploy/docker-compose.yml must pin a ghcr.io/binbat/live777-server:<tag> image"
    );
    for img in &ci_images {
        let tag = img
            .strip_prefix("ghcr.io/binbat/live777-server:")
            .unwrap_or("");
        assert!(!tag.is_empty(), "live777 image tag in ci.yml must be non-empty");
    }
    assert_eq!(
        ci_images, compose_images,
        "live777-server image tag in .github/workflows/ci.yml must match deploy/docker-compose.yml verbatim"
    );
}

#[test]
fn test_e2e_live777_config_and_dockerignore_hygiene() {
    let live777_ci = read_repo_file("e2e/live777.ci.toml");
    assert!(
        live777_ci.contains("127.0.0.1:7777"),
        "e2e/live777.ci.toml must bind 127.0.0.1:7777"
    );
    assert!(
        live777_ci.contains("ci-liveion-secret"),
        "e2e/live777.ci.toml must define ci-liveion-secret"
    );

    let dockerignore = read_repo_file(".dockerignore");
    let ignored_entries: HashSet<&str> = dockerignore
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    for entry in ["e2e/", ".github/", "docs/", "target/", ".git/", ".worktrees/"] {
        assert!(
            ignored_entries.contains(entry),
            ".dockerignore must exclude `{entry}`"
        );
    }

    let compose = read_repo_file("deploy/docker-compose.yml");
    assert!(
        compose.contains("STREALOME_IMAGE"),
        "deploy/docker-compose.yml must define STREALOME_IMAGE"
    );

    let env_example = read_repo_file("deploy/.env.example");
    assert!(
        env_example.contains("STREALOME_IMAGE"),
        "deploy/.env.example must document STREALOME_IMAGE"
    );
}

fn strip_js_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\'' || bytes[i] == b'"' || bytes[i] == b'`' {
            let quote = bytes[i];
            out.push(quote as char);
            i += 1;
            while i < bytes.len() {
                let ch = src[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if ch == '\\' && i < bytes.len() {
                    let esc = src[i..].chars().next().unwrap();
                    out.push(esc);
                    i += esc.len_utf8();
                } else if ch as u32 == quote as u32 {
                    break;
                }
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn collect_html_ids(html: &str) -> HashSet<String> {
    let mut ids = HashSet::new();
    let bytes = html.as_bytes();
    for quote in ['"', '\''] {
        let pattern = format!("id={quote}");
        let mut search_from = 0;
        while let Some(rel_idx) = html[search_from..].find(&pattern) {
            let abs_idx = search_from + rel_idx;
            let is_attr_boundary = abs_idx == 0
                || !matches!(
                    bytes[abs_idx - 1],
                    b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b':'
                );
            let start = abs_idx + pattern.len();
            if let Some(end_rel) = html[start..].find(quote) {
                if is_attr_boundary {
                    let id = html[start..start + end_rel].trim();
                    if !id.is_empty() && !id.contains("${") {
                        ids.insert(id.to_string());
                    }
                }
                search_from = start + end_rel + 1;
            } else {
                break;
            }
        }
    }
    ids
}

fn collect_js_assigned_ids(js_src: &str) -> HashSet<String> {
    let stripped = strip_js_comments(js_src);
    let mut ids = HashSet::new();
    let mut search_from = 0;
    while let Some(rel_idx) = stripped[search_from..].find(".id") {
        let after_dot_id = search_from + rel_idx + 3;
        let next_char = stripped[after_dot_id..].chars().next();
        if next_char.is_none_or(|c| c.is_ascii_alphanumeric() || c == '_') {
            search_from = after_dot_id;
            continue;
        }
        let rest = stripped[after_dot_id..].trim_start();
        if let Some(after_eq) = rest.strip_prefix('=') {
            if !after_eq.starts_with('=') {
                let rhs = after_eq.trim_start();
                if let Some(quote) = rhs.chars().next().filter(|&c| c == '\'' || c == '"') {
                    let after_quote = &rhs[quote.len_utf8()..];
                    if let Some(end_idx) = after_quote.find(quote) {
                        let id = after_quote[..end_idx].trim();
                        if !id.is_empty() {
                            ids.insert(id.to_string());
                        }
                    }
                }
            }
        }
        search_from = after_dot_id;
    }
    ids
}

fn parse_template_literal(
    src: &str,
    mut i: usize,
    out: &mut Vec<String>,
) -> usize {
    let bytes = src.as_bytes();
    let mut chunk = String::new();
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let esc = src[i + 1..].chars().next().unwrap();
            chunk.push('\\');
            chunk.push(esc);
            i += 1 + esc.len_utf8();
        } else if bytes[i] == b'`' {
            if !chunk.is_empty() {
                out.push(chunk);
            }
            return i + 1;
        } else if i + 1 < bytes.len() && bytes[i] == b'$' && bytes[i + 1] == b'{' {
            if !chunk.is_empty() {
                out.push(std::mem::take(&mut chunk));
            }
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                match bytes[i] {
                    b'\'' | b'"' => {
                        let quote = bytes[i];
                        i = parse_quoted_string(src, i + 1, quote, out);
                    }
                    b'`' => {
                        i = parse_template_literal(src, i + 1, out);
                    }
                    b'{' => {
                        depth += 1;
                        i += 1;
                    }
                    b'}' => {
                        depth -= 1;
                        i += 1;
                    }
                    _ => {
                        let ch = src[i..].chars().next().unwrap();
                        i += ch.len_utf8();
                    }
                }
            }
        } else {
            let ch = src[i..].chars().next().unwrap();
            chunk.push(ch);
            i += ch.len_utf8();
        }
    }
    if !chunk.is_empty() {
        out.push(chunk);
    }
    i
}

fn parse_quoted_string(src: &str, mut i: usize, quote: u8, out: &mut Vec<String>) -> usize {
    let bytes = src.as_bytes();
    let mut buf = String::new();
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let esc = src[i + 1..].chars().next().unwrap();
            buf.push('\\');
            buf.push(esc);
            i += 1 + esc.len_utf8();
        } else if bytes[i] == quote {
            if !buf.is_empty() {
                out.push(buf);
            }
            return i + 1;
        } else {
            let ch = src[i..].chars().next().unwrap();
            buf.push(ch);
            i += ch.len_utf8();
        }
    }
    if !buf.is_empty() {
        out.push(buf);
    }
    i
}

fn extract_string_literals(src: &str) -> Vec<String> {
    let stripped = strip_js_comments(src);
    let bytes = stripped.as_bytes();
    let mut literals = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' => {
                let quote = bytes[i];
                i = parse_quoted_string(&stripped, i + 1, quote, &mut literals);
            }
            b'`' => {
                i = parse_template_literal(&stripped, i + 1, &mut literals);
            }
            _ => {
                let ch = stripped[i..].chars().next().unwrap();
                i += ch.len_utf8();
            }
        }
    }

    literals
}

fn extract_css_id_selectors(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut selectors = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'#' {
            let prev = if i > 0 { Some(bytes[i - 1]) } else { None };
            let url_or_escape_prefix = matches!(prev, Some(b'\\' | b'/' | b'?' | b'&' | b'='));
            if !url_or_escape_prefix {
                let rest = &text[i + 1..];
                let mut end = 0usize;
                for (offset, ch) in rest.char_indices() {
                    if offset == 0 {
                        if !(ch.is_ascii_alphabetic() || ch == '_') {
                            break;
                        }
                    } else if !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
                        break;
                    }
                    end = offset + ch.len_utf8();
                }
                if end > 0 {
                    let id = &rest[..end];
                    let looks_like_hex_color = matches!(id.len(), 3 | 4 | 6 | 8)
                        && id.chars().all(|c| c.is_ascii_hexdigit());
                    if !looks_like_hex_color {
                        selectors.push(id.to_string());
                    }
                    i += 1 + end;
                    continue;
                }
            }
        }
        i += 1;
    }

    selectors
}

#[test]
fn test_e2e_spec_dom_id_selectors_exist_in_frontend_html() {
    let mut known_ids = HashSet::new();

    for required_html in [
        "frontend/stream.html",
        "frontend/index.html",
        "frontend/login.html",
        "frontend/register.html",
    ] {
        assert!(
            repo_path(required_html).is_file(),
            "{required_html} must exist"
        );
    }

    for entry in std::fs::read_dir(repo_path("frontend")).expect("read frontend/") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) == Some("html") {
            let html = std::fs::read_to_string(&path).expect("read html file");
            known_ids.extend(collect_html_ids(&html));
        }
    }

    for entry in std::fs::read_dir(repo_path("frontend/public/js")).expect("read frontend/public/js") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) == Some("js") {
            let js = std::fs::read_to_string(&path).expect("read js file");
            known_ids.extend(collect_js_assigned_ids(&js));
        }
    }

    assert!(
        known_ids.contains("streamVideo"),
        "expected dynamic ID `streamVideo` to be collected from frontend/public/js/player.js"
    );

    let e2e_tests_dir = repo_path("e2e/tests");
    let mut spec_paths: Vec<PathBuf> = std::fs::read_dir(&e2e_tests_dir)
        .expect("read e2e/tests")
        .map(|e| e.expect("dir entry").path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".spec.ts"))
        })
        .collect();
    spec_paths.sort();

    assert!(
        spec_paths.len() >= 4,
        "expected at least 4 E2E spec files in e2e/tests/, found {}",
        spec_paths.len()
    );

    let mut all_extracted_ids = BTreeSet::new();
    let mut missing = Vec::new();

    for spec_path in &spec_paths {
        let spec_name = spec_path.file_name().unwrap().to_string_lossy().into_owned();
        let content = std::fs::read_to_string(spec_path).expect("read spec file");
        for literal in extract_string_literals(&content) {
            for id in extract_css_id_selectors(&literal) {
                all_extracted_ids.insert(id.clone());
                if !known_ids.contains(&id) {
                    missing.push(format!("{spec_name}: #{id}"));
                }
            }
        }
    }

    for expected_selector in [
        "broadcastBtn",
        "streamVideo",
        "registerForm",
        "loginForm",
        "rooms-grid",
        "obsStageCard",
    ] {
        assert!(
            all_extracted_ids.contains(expected_selector),
            "selector extractor missed expected selector `#{expected_selector}`"
        );
    }

    assert!(
        missing.is_empty(),
        "E2E specs reference DOM #id selector(s) missing from frontend/*.html and frontend/public/js/*.js:\n{}",
        missing.join("\n")
    );
}
