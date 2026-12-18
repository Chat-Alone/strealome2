use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

fn repo_path(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn read_repo_file(rel: &str) -> String {
    let path = repo_path(rel);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

fn extract_live777_images(src: &str) -> BTreeSet<String> {
    let prefix = "ghcr.io/binbat/live777-server:";
    let mut images = BTreeSet::new();
    let mut offset = 0;
    while let Some(rel_idx) = src[offset..].find(prefix) {
        let start = offset + rel_idx;
        let rest = &src[start..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '}' | '"' | '\'' | ','))
            .unwrap_or(rest.len());
        images.insert(rest[..end].to_string());
        offset = start + end;
    }
    images
}

/// Strips `#` comments while preserving single- and double-quoted strings.
fn strip_hash_comments(src: &str, require_whitespace_before_hash: bool) -> String {
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        let mut in_single = false;
        let mut in_double = false;
        let mut escaped = false;
        let mut cut = line.len();
        let bytes = line.as_bytes();
        for (idx, ch) in line.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if in_double {
                if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_double = false;
                }
            } else if in_single {
                if ch == '\'' {
                    in_single = false;
                }
            } else {
                match ch {
                    '\'' => in_single = true,
                    '"' => in_double = true,
                    '#' if !require_whitespace_before_hash
                        || idx == 0
                        || bytes[idx - 1].is_ascii_whitespace() =>
                    {
                        cut = idx;
                        break;
                    }
                    _ => {}
                }
            }
        }
        out.push_str(line[..cut].trim_end());
        out.push('\n');
    }
    out
}

/// Strips YAML `#` comments while preserving quoted strings.
fn strip_yaml_comments(yaml: &str) -> String {
    strip_hash_comments(yaml, true)
}

/// Strips TOML `#` comments while preserving quoted strings.
fn strip_toml_comments(toml: &str) -> String {
    strip_hash_comments(toml, false)
}

fn ends_quoted_scalar(text: &str, quote: char) -> bool {
    let mut chars = text.chars().peekable();
    let mut open = false;
    while let Some(ch) = chars.next() {
        if !open {
            if ch == quote {
                open = true;
            }
            continue;
        }
        if quote == '"' && ch == '\\' {
            let _ = chars.next();
        } else if quote == '\'' && ch == '\'' {
            if chars.peek() == Some(&'\'') {
                let _ = chars.next();
            } else {
                open = false;
            }
        } else if ch == quote {
            open = false;
        }
    }
    !open
}

fn extract_yaml_run_blocks(yaml: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let lines: Vec<&str> = yaml.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let indent = line.len() - line.trim_start_matches(' ').len();
        let trimmed = line.trim_start_matches(' ');
        let (is_seq_item, map_indent, after_dash) = if let Some(rest) = trimmed.strip_prefix("- ") {
            let extra = rest.len() - rest.trim_start_matches(' ').len();
            (true, indent + 2 + extra, rest.trim_start_matches(' '))
        } else {
            (false, indent, trimmed)
        };

        if let Some(after_run) = after_dash.strip_prefix("run:") {
            let inline = after_run.trim();
            if inline.is_empty() || inline.starts_with('|') || inline.starts_with('>') {
                let mut block = String::new();
                let mut threshold: Option<usize> = None;
                i += 1;
                while i < lines.len() {
                    let next = lines[i];
                    if next.trim().is_empty() {
                        block.push('\n');
                        i += 1;
                        continue;
                    }
                    let next_indent = next.len() - next.trim_start_matches(' ').len();
                    let min_indent = *threshold.get_or_insert_with(|| {
                        if is_seq_item && next_indent > indent && next_indent <= map_indent {
                            indent
                        } else {
                            map_indent
                        }
                    });
                    if next_indent <= min_indent {
                        break;
                    }
                    block.push_str(next.trim_start());
                    block.push('\n');
                    i += 1;
                }
                blocks.push(block);
                continue;
            } else if inline.starts_with('"') || inline.starts_with('\'') {
                let quote = inline.chars().next().unwrap();
                let mut scalar = inline.to_string();
                i += 1;
                while !ends_quoted_scalar(&scalar, quote) && i < lines.len() {
                    scalar.push('\n');
                    scalar.push_str(lines[i]);
                    i += 1;
                }
                blocks.push(scalar);
                continue;
            } else {
                blocks.push(inline.to_string());
            }
        }
        i += 1;
    }

    blocks
}

fn expr_references_secrets(expr: &str) -> bool {
    let bytes = expr.as_bytes();
    let needle = b"secrets";
    let mut offset = 0;
    while let Some(rel) = expr[offset..].find("secrets") {
        let start = offset + rel;
        let end = start + needle.len();
        let before_ok = start == 0
            || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
        let after_ok =
            end == bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
        if before_ok && after_ok {
            return true;
        }
        offset = end;
    }
    false
}

fn check_run_blocks_no_secrets_expr(yaml: &str) -> Result<(), String> {
    let run_blocks = extract_yaml_run_blocks(yaml);
    if run_blocks.is_empty() {
        return Err("workflow must contain at least one run: step".to_string());
    }
    for block in &run_blocks {
        let mut rest = block.as_str();
        while let Some(open) = rest.find("${{") {
            let after_open = &rest[open + 3..];
            let expr = match after_open.find("}}") {
                Some(close) => &after_open[..close],
                None => after_open,
            };
            if expr_references_secrets(expr) {
                return Err(format!(
                    "run: block must not interpolate GitHub secrets directly in shell script: ${{{{ {expr} }}}}"
                ));
            }
            rest = &after_open[expr.len()..];
        }
    }
    Ok(())
}

fn extract_jobs_sections(yaml_no_comments: &str) -> BTreeMap<String, String> {
    let mut jobs = BTreeMap::new();
    let lines: Vec<&str> = yaml_no_comments.lines().collect();
    let Some(jobs_idx) = lines.iter().position(|l| l.trim() == "jobs:") else {
        return jobs;
    };

    let mut i = jobs_idx + 1;
    let mut job_indent: Option<usize> = None;
    let mut current_name: Option<String> = None;
    let mut current_body = String::new();

    while i < lines.len() {
        let line = lines[i];
        if line.trim().is_empty() {
            if current_name.is_some() {
                current_body.push('\n');
            }
            i += 1;
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent == 0 {
            break;
        }
        let j_indent = *job_indent.get_or_insert(indent);
        if indent == j_indent {
            if let Some(prev_name) = current_name.take() {
                jobs.insert(prev_name, std::mem::take(&mut current_body));
            }
            let trimmed = line.trim();
            if let Some(name) = trimmed.strip_suffix(':') {
                current_name = Some(name.trim().to_string());
            }
        } else if indent > j_indent && current_name.is_some() {
            current_body.push_str(line);
            current_body.push('\n');
        }
        i += 1;
    }

    if let Some(prev_name) = current_name.take() {
        jobs.insert(prev_name, current_body);
    }
    jobs
}

fn extract_job_needs(job_body: &str) -> Vec<String> {
    let lines: Vec<&str> = job_body.lines().collect();
    let mut needs = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if let Some(after) = trimmed.strip_prefix("needs:") {
            let needs_indent = line.len() - line.trim_start_matches(' ').len();
            let val = after.trim();
            if let Some(inner) = val.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                for item in inner.split(',') {
                    let clean = item.trim().trim_matches(|c| c == '"' || c == '\'');
                    if !clean.is_empty() {
                        needs.push(clean.to_string());
                    }
                }
            } else if !val.is_empty() {
                let clean = val.trim_matches(|c| c == '"' || c == '\'');
                if !clean.is_empty() {
                    needs.push(clean.to_string());
                }
            } else {
                for next in &lines[idx + 1..] {
                    if next.trim().is_empty() {
                        continue;
                    }
                    let next_indent = next.len() - next.trim_start_matches(' ').len();
                    if next_indent <= needs_indent {
                        break;
                    }
                    if let Some(item) = next.trim().strip_prefix("- ") {
                        let clean = item.trim().trim_matches(|c| c == '"' || c == '\'');
                        if !clean.is_empty() {
                            needs.push(clean.to_string());
                        }
                    }
                }
            }
            break;
        }
    }
    needs
}

fn has_yaml_key_value(yaml_no_comments: &str, key: &str, expected_value: &str) -> bool {
    let prefix = format!("{key}:");
    yaml_no_comments.lines().any(|line| {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix(&prefix) else {
            return false;
        };
        let clean = rest.trim().trim_matches(|c| c == '"' || c == '\'');
        clean == expected_value
    })
}

fn contains_secrets_binding(yaml_no_comments: &str, secret_name: &str) -> bool {
    let expected = format!("secrets.{secret_name}");
    let mut rest = yaml_no_comments;
    while let Some(open) = rest.find("${{") {
        let after_open = &rest[open + 3..];
        let Some(close) = after_open.find("}}") else {
            break;
        };
        let expr = &after_open[..close];
        if expr.split_whitespace().collect::<String>().contains(&expected) {
            return true;
        }
        rest = &after_open[close + 2..];
    }
    false
}

fn extract_and_validate_live777_images(
    src_no_comments: &str,
    source_name: &str,
) -> Result<BTreeSet<String>, String> {
    let images = extract_live777_images(src_no_comments);
    if images.is_empty() {
        return Err(format!(
            "{source_name} must pin ghcr.io/binbat/live777-server:<tag>"
        ));
    }
    for img in &images {
        let tag = img
            .strip_prefix("ghcr.io/binbat/live777-server:")
            .unwrap_or("");
        if tag.is_empty() {
            return Err(format!(
                "live777 image tag in {source_name} must be non-empty"
            ));
        }
    }
    Ok(images)
}

fn validate_live777_image_parity(
    ci_raw: &str,
    compose_raw: &str,
    env_example_raw: &str,
    e2e_readme_raw: &str,
) -> Result<(), String> {
    let ci_images =
        extract_and_validate_live777_images(&strip_yaml_comments(ci_raw), ".github/workflows/ci.yml")?;
    let compose_images = extract_and_validate_live777_images(
        &strip_yaml_comments(compose_raw),
        "deploy/docker-compose.yml",
    )?;
    let env_images = extract_and_validate_live777_images(
        &strip_hash_comments(env_example_raw, true),
        "deploy/.env.example",
    )?;
    let readme_images = extract_and_validate_live777_images(e2e_readme_raw, "e2e/README.md")?;

    for (label, images) in [
        ("deploy/docker-compose.yml", &compose_images),
        ("deploy/.env.example", &env_images),
        ("e2e/README.md", &readme_images),
    ] {
        if &ci_images != images {
            return Err(format!(
                "live777-server image tag in .github/workflows/ci.yml ({ci_images:?}) must match {label} ({images:?})"
            ));
        }
    }

    Ok(())
}

fn has_toml_kv_containing(toml_no_comments: &str, key: &str, expected_substr: &str) -> bool {
    toml_no_comments.lines().any(|line| {
        let trimmed = line.trim();
        trimmed
            .split_once('=')
            .is_some_and(|(lhs, rhs)| lhs.trim() == key && rhs.contains(expected_substr))
    })
}

fn validate_live777_toml_v0102_schema(toml_raw: &str, label: &str) -> Result<(), String> {
    let stripped = strip_toml_comments(toml_raw);
    for line in stripped.lines() {
        let trimmed = line.trim();
        let Some((lhs, rhs)) = trimmed.split_once('=') else {
            continue;
        };
        let key = lhs.trim();
        let val = rhs.trim();
        if key == "cors" && val != "true" && val != "false" {
            return Err(format!(
                "{label}: live777 v0.10.2 requires boolean `cors` (true/false), got `{val}`"
            ));
        }
        if key == "ice_addrs" {
            return Err(format!(
                "{label}: live777 v0.10.2 uses `[webrtc].ice_udp_addrs`, not `ice_addrs`"
            ));
        }
    }
    if !has_toml_kv_containing(&stripped, "ice_udp_addrs", "[") {
        return Err(format!(
            "{label} must define an uncommented `[webrtc].ice_udp_addrs = [...]`"
        ));
    }
    Ok(())
}

fn validate_live777_ci_toml(toml_raw: &str) -> Result<(), String> {
    validate_live777_toml_v0102_schema(toml_raw, "e2e/live777.ci.toml")?;
    let stripped = strip_toml_comments(toml_raw);
    if !has_toml_kv_containing(&stripped, "listen", r#""127.0.0.1:7777""#) {
        return Err(
            "e2e/live777.ci.toml must define an uncommented `listen = \"127.0.0.1:7777\"`".into(),
        );
    }
    if !has_toml_kv_containing(&stripped, "ice_udp_addrs", r#""127.0.0.1:0""#) {
        return Err(
            "e2e/live777.ci.toml must define an uncommented `ice_udp_addrs = [\"127.0.0.1:0\"]` for loopback CI"
                .into(),
        );
    }
    if !has_toml_kv_containing(&stripped, "ice_lite", "true") {
        return Err(
            "e2e/live777.ci.toml must set `ice_lite = true` so Chromium mDNS candidates connect cleanly"
                .into(),
        );
    }
    if !has_toml_kv_containing(&stripped, "tokens", r#""ci-liveion-secret""#) {
        return Err(
            "e2e/live777.ci.toml must define an uncommented `tokens` entry containing `ci-liveion-secret`"
                .into(),
        );
    }
    Ok(())
}

fn validate_compose_strealome_image(compose_raw: &str) -> Result<(), String> {
    let compose = strip_yaml_comments(compose_raw);
    let has_active_strealome_image = compose.lines().any(|line| {
        line.trim()
            .strip_prefix("image:")
            .is_some_and(|val| val.contains("STREALOME_IMAGE"))
    });
    if !has_active_strealome_image {
        return Err(
            "deploy/docker-compose.yml must define an uncommented `image:` line referencing STREALOME_IMAGE"
                .into(),
        );
    }
    Ok(())
}

fn validate_ci_workflow(ci_raw: &str, compose_raw: &str) -> Result<(), String> {
    let ci = strip_yaml_comments(ci_raw);
    let compose = strip_yaml_comments(compose_raw);

    if ci.contains("actions-rs/toolchain") {
        return Err(".github/workflows/ci.yml must not use deprecated actions-rs/toolchain".into());
    }
    if !ci.contains("push_image") {
        return Err(".github/workflows/ci.yml must define push_image workflow_dispatch input".into());
    }
    if !ci.contains("tr '[:upper:]' '[:lower:]'") {
        return Err(".github/workflows/ci.yml must lowercase ACR image/registry names".into());
    }

    let jobs = extract_jobs_sections(&ci);
    if !jobs.contains_key("rust-test") {
        return Err(".github/workflows/ci.yml must define `rust-test` job".into());
    }
    let e2e_job = jobs
        .get("e2e")
        .ok_or_else(|| ".github/workflows/ci.yml must define `e2e` job".to_string())?;
    let docker_job = jobs
        .get("docker-acr")
        .ok_or_else(|| ".github/workflows/ci.yml must define `docker-acr` job".to_string())?;

    let e2e_needs = extract_job_needs(e2e_job);
    if e2e_needs != ["rust-test"] {
        return Err(format!(
            "`e2e` job must have `needs: [rust-test]`, got {e2e_needs:?}"
        ));
    }

    let docker_needs = extract_job_needs(docker_job);
    if docker_needs != ["rust-test", "e2e"] {
        return Err(format!(
            "`docker-acr` job must have `needs: [rust-test, e2e]`, got {docker_needs:?}"
        ));
    }

    if !has_yaml_key_value(e2e_job, "E2E_REQUIRE_LIVEION", "1") {
        return Err("`e2e` job must set `E2E_REQUIRE_LIVEION: \"1\"`".into());
    }

    for secret in [
        "ALIYUN_ACR_ADDR_PREFIX",
        "STREALOME_2_ALIYUN_ACR_REPO_NAME",
        "ALIYUN_ACR_USERNAME",
        "ALIYUN_ACR_PASSWORD",
    ] {
        if !contains_secrets_binding(docker_job, secret) {
            return Err(format!(
                "`docker-acr` job must bind `${{{{ secrets.{secret} }}}}`"
            ));
        }
    }

    if !has_yaml_key_value(docker_job, "provenance", "false") {
        return Err(
            "`docker-acr` job must set `provenance: false` for Aliyun ACR manifest compatibility"
                .into(),
        );
    }
    if !has_yaml_key_value(docker_job, "sbom", "false") {
        return Err(
            "`docker-acr` job must set `sbom: false` for Aliyun ACR manifest compatibility".into(),
        );
    }

    check_run_blocks_no_secrets_expr(ci_raw)?;

    let ci_images = extract_and_validate_live777_images(&ci, ".github/workflows/ci.yml")?;
    let compose_images =
        extract_and_validate_live777_images(&compose, "deploy/docker-compose.yml")?;
    if ci_images != compose_images {
        return Err(format!(
            "live777-server image tag in ci.yml ({ci_images:?}) must match deploy/docker-compose.yml ({compose_images:?})"
        ));
    }

    Ok(())
}

#[test]
fn test_ci_workflow_replaces_legacy_and_wires_acr_and_e2e() {
    assert!(
        !repo_path(".github/workflows/ci-cd.yml").exists(),
        ".github/workflows/ci-cd.yml must be deleted"
    );

    let ci = read_repo_file(".github/workflows/ci.yml");
    let compose = read_repo_file("deploy/docker-compose.yml");
    let env_example = read_repo_file("deploy/.env.example");
    let e2e_readme = read_repo_file("e2e/README.md");

    validate_ci_workflow(&ci, &compose).unwrap_or_else(|e| panic!("{e}"));
    validate_live777_image_parity(&ci, &compose, &env_example, &e2e_readme)
        .unwrap_or_else(|e| panic!("{e}"));
}

#[test]
fn test_e2e_live777_config_and_dockerignore_hygiene() {
    let live777_ci = read_repo_file("e2e/live777.ci.toml");
    validate_live777_ci_toml(&live777_ci).unwrap_or_else(|e| panic!("{e}"));

    let live777_deploy = read_repo_file("deploy/live777.toml");
    validate_live777_toml_v0102_schema(&live777_deploy, "deploy/live777.toml")
        .unwrap_or_else(|e| panic!("{e}"));

    let ci_yml = read_repo_file(".github/workflows/ci.yml");
    assert!(
        ci_yml.contains("http://127.0.0.1:7777/api/streams/"),
        ".github/workflows/ci.yml must health-check live777 at /api/streams/ (with trailing slash per live777 v0.10.2 api::path::streams(\"\"))"
    );
    let liveion_helper = read_repo_file("e2e/helpers/liveion.ts");
    assert!(
        liveion_helper.contains("/api/streams/"),
        "e2e/helpers/liveion.ts must probe live777 at /api/streams/ (with trailing slash per live777 v0.10.2)"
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
    validate_compose_strealome_image(&compose).unwrap_or_else(|e| panic!("{e}"));

    let env_example = read_repo_file("deploy/.env.example");
    assert!(
        env_example.contains("STREALOME_IMAGE"),
        "deploy/.env.example must document STREALOME_IMAGE"
    );
    let env_uncommented = strip_hash_comments(&env_example, true);
    assert!(
        env_uncommented.contains("LIVE777_IMAGE="),
        "deploy/.env.example must define an uncommented LIVE777_IMAGE="
    );

    let e2e_readme = read_repo_file("e2e/README.md");
    assert!(
        e2e_readme.contains(r#""$(pwd)/live777.ci.toml:/etc/live777/live777.toml:ro""#)
            && !e2e_readme.contains("$(pwd)/e2e/live777.ci.toml"),
        "e2e/README.md must mount $(pwd)/live777.ci.toml from e2e/ without a duplicate e2e/ prefix"
    );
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

fn is_regex_preceding_keyword(ident: &str) -> bool {
    matches!(
        ident,
        "return"
            | "throw"
            | "case"
            | "default"
            | "typeof"
            | "void"
            | "delete"
            | "await"
            | "yield"
            | "in"
            | "instanceof"
            | "new"
            | "of"
            | "else"
            | "do"
    )
}

struct JsLexOutput {
    code_without_comments: String,
    string_literals: Vec<String>,
}

fn skip_regex_literal(src: &str, mut i: usize, code_out: &mut String) -> usize {
    let bytes = src.as_bytes();
    code_out.push('/');
    let mut in_char_class = false;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let esc = src[i + 1..].chars().next().unwrap();
            code_out.push('\\');
            code_out.push(esc);
            i += 1 + esc.len_utf8();
        } else if bytes[i] == b'[' {
            in_char_class = true;
            code_out.push('[');
            i += 1;
        } else if bytes[i] == b']' && in_char_class {
            in_char_class = false;
            code_out.push(']');
            i += 1;
        } else if bytes[i] == b'/' && !in_char_class {
            code_out.push('/');
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                code_out.push(bytes[i] as char);
                i += 1;
            }
            return i;
        } else if bytes[i] == b'\n' {
            return i;
        } else {
            let ch = src[i..].chars().next().unwrap();
            code_out.push(ch);
            i += ch.len_utf8();
        }
    }
    i
}

fn lex_quoted_string(
    src: &str,
    mut i: usize,
    quote: u8,
    code_out: &mut String,
    literals: &mut Vec<String>,
) -> usize {
    let bytes = src.as_bytes();
    code_out.push(quote as char);
    let mut buf = String::new();
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let esc = src[i + 1..].chars().next().unwrap();
            code_out.push('\\');
            code_out.push(esc);
            buf.push('\\');
            buf.push(esc);
            i += 1 + esc.len_utf8();
        } else if bytes[i] == quote {
            code_out.push(quote as char);
            if !buf.is_empty() {
                literals.push(buf);
            }
            return i + 1;
        } else {
            let ch = src[i..].chars().next().unwrap();
            code_out.push(ch);
            buf.push(ch);
            i += ch.len_utf8();
        }
    }
    if !buf.is_empty() {
        literals.push(buf);
    }
    i
}

fn lex_template_literal(
    src: &str,
    mut i: usize,
    code_out: &mut String,
    literals: &mut Vec<String>,
) -> usize {
    let bytes = src.as_bytes();
    code_out.push('`');
    let mut chunk = String::new();
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let esc = src[i + 1..].chars().next().unwrap();
            code_out.push('\\');
            code_out.push(esc);
            chunk.push('\\');
            chunk.push(esc);
            i += 1 + esc.len_utf8();
        } else if bytes[i] == b'`' {
            code_out.push('`');
            if !chunk.is_empty() {
                literals.push(chunk);
            }
            return i + 1;
        } else if i + 1 < bytes.len() && bytes[i] == b'$' && bytes[i + 1] == b'{' {
            if !chunk.is_empty() {
                literals.push(std::mem::take(&mut chunk));
            }
            code_out.push_str("${");
            i = lex_js_ts_scope(src, i + 2, true, code_out, literals);
        } else {
            let ch = src[i..].chars().next().unwrap();
            code_out.push(ch);
            chunk.push(ch);
            i += ch.len_utf8();
        }
    }
    if !chunk.is_empty() {
        literals.push(chunk);
    }
    i
}

fn lex_js_ts_scope(
    src: &str,
    mut i: usize,
    stop_on_close_brace: bool,
    code_out: &mut String,
    literals: &mut Vec<String>,
) -> usize {
    let bytes = src.as_bytes();
    let mut brace_depth = if stop_on_close_brace { 1usize } else { 0usize };
    let mut can_start_regex = true;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' || b == b'"' {
            i = lex_quoted_string(src, i + 1, b, code_out, literals);
            can_start_regex = false;
        } else if b == b'`' {
            i = lex_template_literal(src, i + 1, code_out, literals);
            can_start_regex = false;
        } else if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            code_out.push(' ');
        } else if b == b'/' {
            if can_start_regex {
                i = skip_regex_literal(src, i + 1, code_out);
                can_start_regex = false;
            } else {
                code_out.push('/');
                i += 1;
                can_start_regex = true;
            }
        } else if b == b'{' {
            code_out.push('{');
            if stop_on_close_brace {
                brace_depth += 1;
            }
            i += 1;
            can_start_regex = true;
        } else if b == b'}' {
            code_out.push('}');
            i += 1;
            if stop_on_close_brace {
                brace_depth -= 1;
                if brace_depth == 0 {
                    return i;
                }
            }
            can_start_regex = false;
        } else if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            let ident = &src[start..i];
            code_out.push_str(ident);
            can_start_regex = is_regex_preceding_keyword(ident);
        } else if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_')
            {
                i += 1;
            }
            code_out.push_str(&src[start..i]);
            can_start_regex = false;
        } else if b.is_ascii_whitespace() {
            code_out.push(b as char);
            i += 1;
        } else {
            let ch = src[i..].chars().next().unwrap();
            code_out.push(ch);
            i += ch.len_utf8();
            can_start_regex = matches!(
                ch,
                '(' | '[' | ',' | ';' | ':' | '?' | '=' | '!' | '&' | '|' | '^' | '~' | '+' | '-' | '*' | '%' | '<' | '>'
            );
        }
    }
    i
}

fn lex_js_ts(src: &str) -> JsLexOutput {
    let mut code_without_comments = String::with_capacity(src.len());
    let mut string_literals = Vec::new();
    lex_js_ts_scope(src, 0, false, &mut code_without_comments, &mut string_literals);
    JsLexOutput {
        code_without_comments,
        string_literals,
    }
}

fn collect_js_assigned_ids(js_src: &str) -> HashSet<String> {
    let stripped = lex_js_ts(js_src).code_without_comments;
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

fn extract_string_literals(src: &str) -> Vec<String> {
    lex_js_ts(src).string_literals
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

#[test]
fn test_parser_edge_case_regex_literal_before_selector() {
    let sample = r#"
        await expect(page.locator('#obsWhipUrlBlock')).toHaveAttribute('data-copy', /\/rtc\/whip\//); await page.locator('#afterRegex').click();
        await page.waitForURL(/\/share\/[^/]+/, { timeout: 1000 }); page.locator('#afterCharClassRegex');
        const reWithQuoteAndComment = /['"/*]/; page.locator('#afterTrickyRegex');
        const ratio = 10 / 2; page.locator('#afterDivision');
    "#;
    let extracted: Vec<String> = extract_string_literals(sample)
        .into_iter()
        .flat_map(|lit| extract_css_id_selectors(&lit))
        .collect();
    for expected in [
        "obsWhipUrlBlock",
        "afterRegex",
        "afterCharClassRegex",
        "afterTrickyRegex",
        "afterDivision",
    ] {
        assert!(
            extracted.contains(&expected.to_string()),
            "expected selector `#{expected}` after regex/division, got {extracted:?}"
        );
    }
}

#[test]
fn test_parser_edge_case_template_literal_nested_quotes_and_backticks() {
    let sample = r#"
        const a = `${fn("`")}#afterQuoteBacktick`;
        const b = `${`nested`}#afterNestedTemplate`;
        const c = `${fn('#insideExpr')} #outsideExpr`;
    "#;
    let extracted: Vec<String> = extract_string_literals(sample)
        .into_iter()
        .flat_map(|lit| extract_css_id_selectors(&lit))
        .collect();
    for expected in [
        "afterQuoteBacktick",
        "afterNestedTemplate",
        "insideExpr",
        "outsideExpr",
    ] {
        assert!(
            extracted.contains(&expected.to_string()),
            "expected selector `#{expected}` from nested template literal, got {extracted:?}"
        );
    }
}

#[test]
fn test_parser_edge_case_yaml_run_blocks_and_secrets_hygiene() {
    let dash_indented_secret = "\
jobs:
  docker-acr:
    steps:
      - run: |
       echo ${{ secrets.ALIYUN_ACR_PASSWORD }}
";
    let blocks = extract_yaml_run_blocks(dash_indented_secret);
    assert_eq!(blocks.len(), 1);
    assert!(
        blocks[0].contains("secrets.ALIYUN_ACR_PASSWORD"),
        "must capture `- run: |` body indented 1 space deeper than `-`"
    );
    assert!(
        check_run_blocks_no_secrets_expr(dash_indented_secret).is_err(),
        "must reject `${{{{ secrets.* }}}}` inside `- run: |` indented 1 space deeper than `-`"
    );

    let multiline_quoted_secret = "\
jobs:
  docker-acr:
    steps:
      - run: \"echo ok &&
          echo ${{ secrets.ALIYUN_ACR_PASSWORD }}\"
";
    assert!(
        check_run_blocks_no_secrets_expr(multiline_quoted_secret).is_err(),
        "must reject `${{{{ secrets.* }}}}` in multi-line quoted `run:` scalar"
    );

    let shell_comment_only = "\
jobs:
  docker-acr:
    steps:
      - run: |
          # Note: check secrets.txt in vault
          echo done
";
    assert!(
        check_run_blocks_no_secrets_expr(shell_comment_only).is_ok(),
        "plain shell comment mentioning `secrets.` must not false-fail"
    );
}

#[test]
fn test_ci_validator_rejects_bad_liveion_flag_and_wrong_needs() {
    let valid_ci = read_repo_file(".github/workflows/ci.yml");
    let valid_compose = read_repo_file("deploy/docker-compose.yml");
    assert!(validate_ci_workflow(&valid_ci, &valid_compose).is_ok());

    let bad_liveion = valid_ci.replace(r#"E2E_REQUIRE_LIVEION: "1""#, r#"E2E_REQUIRE_LIVEION: "0""#);
    assert!(
        validate_ci_workflow(&bad_liveion, &valid_compose).is_err(),
        "must reject E2E_REQUIRE_LIVEION: \"0\""
    );

    let commented_liveion = valid_ci.replace(r#"E2E_REQUIRE_LIVEION: "1""#, r#"# E2E_REQUIRE_LIVEION: "1""#);
    assert!(
        validate_ci_workflow(&commented_liveion, &valid_compose).is_err(),
        "must reject commented-out E2E_REQUIRE_LIVEION"
    );

    let wrong_needs = valid_ci.replace("needs: [rust-test, e2e]", "needs: [rust-test]");
    assert!(
        validate_ci_workflow(&wrong_needs, &valid_compose).is_err(),
        "must reject docker-acr missing `e2e` in `needs:`"
    );

    let missing_secret_binding = valid_ci.replace("${{ secrets.ALIYUN_ACR_PASSWORD }}", "hardcoded");
    assert!(
        validate_ci_workflow(&missing_secret_binding, &valid_compose).is_err(),
        "must reject missing secrets.ALIYUN_ACR_PASSWORD binding"
    );
}

#[test]
fn test_compose_toml_and_image_parity_validators() {
    let valid_ci = read_repo_file(".github/workflows/ci.yml");
    let valid_compose = read_repo_file("deploy/docker-compose.yml");
    let valid_env = read_repo_file("deploy/.env.example");
    let valid_readme = read_repo_file("e2e/README.md");
    let valid_toml = read_repo_file("e2e/live777.ci.toml");

    assert!(validate_compose_strealome_image(&valid_compose).is_ok());
    let commented_compose = valid_compose.replace(
        "image: ${STREALOME_IMAGE:-strealome:local}",
        "# image: ${STREALOME_IMAGE:-strealome:local}",
    );
    assert!(
        validate_compose_strealome_image(&commented_compose).is_err(),
        "commenting out `image: ${{STREALOME_IMAGE:-strealome:local}}` must fail compose validation"
    );

    assert!(validate_live777_ci_toml(&valid_toml).is_ok());
    let commented_listen = valid_toml.replace(
        r#"listen = "127.0.0.1:7777""#,
        r#"# listen = "127.0.0.1:7777""#,
    );
    assert!(
        validate_live777_ci_toml(&commented_listen).is_err(),
        "commenting out `listen = \"127.0.0.1:7777\"` must fail TOML validation"
    );
    let commented_token = valid_toml.replace(
        r#"tokens = ["ci-liveion-secret"]"#,
        r#"# tokens = ["ci-liveion-secret"]"#,
    );
    assert!(
        validate_live777_ci_toml(&commented_token).is_err(),
        "commenting out `tokens` must fail TOML validation"
    );

    let duplicated_ci_image = format!(
        "{valid_ci}\n      # active second step referencing same pinned image\n      - run: echo ghcr.io/binbat/live777-server:0.10.2\n"
    );
    assert!(
        validate_live777_image_parity(&duplicated_ci_image, &valid_compose, &valid_env, &valid_readme)
            .is_ok(),
        "duplicate identical live777 image mentions in ci.yml must deduplicate cleanly"
    );

    let mismatched_env = valid_env.replace(
        "LIVE777_IMAGE=ghcr.io/binbat/live777-server:0.10.2",
        "LIVE777_IMAGE=ghcr.io/binbat/live777-server:0.10.1",
    );
    assert!(
        validate_live777_image_parity(&valid_ci, &valid_compose, &mismatched_env, &valid_readme)
            .is_err(),
        "mismatched LIVE777_IMAGE in deploy/.env.example must fail parity validation"
    );

    let commented_env = valid_env.replace(
        "LIVE777_IMAGE=ghcr.io/binbat/live777-server:0.10.2",
        "# LIVE777_IMAGE=ghcr.io/binbat/live777-server:0.10.2",
    );
    assert!(
        validate_live777_image_parity(&valid_ci, &valid_compose, &commented_env, &valid_readme)
            .is_err(),
        "commented-out LIVE777_IMAGE in deploy/.env.example must fail parity validation"
    );

    let mismatched_readme = valid_readme.replace(
        "ghcr.io/binbat/live777-server:0.10.2",
        "ghcr.io/binbat/live777-server:0.9.9",
    );
    assert!(
        validate_live777_image_parity(&valid_ci, &valid_compose, &valid_env, &mismatched_readme)
            .is_err(),
        "mismatched live777 image in e2e/README.md must fail parity validation"
    );
}

#[test]
fn test_deploy_scripts_and_runtime_hygiene() {
    let gitignore = read_repo_file(".gitignore");
    assert!(
        gitignore
            .lines()
            .any(|l| l.trim() == "deploy/live777.runtime.toml"),
        ".gitignore must exclude generated deploy/live777.runtime.toml"
    );

    let compose = strip_yaml_comments(&read_repo_file("deploy/docker-compose.yml"));
    assert!(
        compose.contains("bundled-caddy"),
        "deploy/docker-compose.yml must gate bundled caddy behind the bundled-caddy profile"
    );
    assert!(
        compose.contains("LIVE777_CONFIG_FILE"),
        "deploy/docker-compose.yml must allow mounting rendered LIVE777_CONFIG_FILE"
    );

    for rel in [
        "deploy/docker-compose.build.yml",
        "deploy/render-live777.sh",
        "deploy/migrate-db.sh",
        "deploy/backup-db.sh",
        "deploy/up.sh",
        "deploy/update.sh",
        "deploy/down.sh",
        "deploy/logs.sh",
        "deploy/README.md",
    ] {
        assert!(repo_path(rel).is_file(), "missing deploy file {rel}");
    }
}

#[test]
fn test_dockerfile_cleans_stub_via_cargo_and_smoke_checks_binary() {
    let dockerfile = read_repo_file("Dockerfile");
    assert!(
        dockerfile.contains("cargo clean --release -p strealome"),
        "Dockerfile must use `cargo clean --release -p strealome` instead of brittle manual target/release/deps rm (Cargo 1.100+ stores artifacts in target/release/build/<pkg>/)"
    );
    assert!(
        !dockerfile.contains("target/release/.fingerprint"),
        "Dockerfile must not rely on legacy target/release/.fingerprint cleanup paths"
    );
    assert!(
        dockerfile.contains("./strealome --help") && dockerfile.contains("--jwt-secret"),
        "Dockerfile final stage must smoke-check `./strealome --help` for `--jwt-secret` so a dummy stub binary cannot be published"
    );
}
