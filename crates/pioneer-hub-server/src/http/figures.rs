use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use pioneer_hub_contract::{
    AssetId, AssetTarget,
    figure::{is_fence_close, parse, parse_fence_open},
};
use sha2::{Digest, Sha256};

fn bad(msg: &str) -> ServerError {
    ServerError::BadRequest(msg.into())
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn invalid() -> ServerError {
    bad("Expected static SVG or PNG within the size limit")
}

// Accept only simple static declarations, never arbitrary CSS expressions.
fn safe_style(style: &str) -> bool {
    style
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .all(|declaration| {
            let Some((property, value)) = declaration.split_once(':') else {
                return false;
            };
            let value = value.trim();
            match property.trim() {
                "background" | "background-color" | "color" | "stroke" | "fill" => {
                    if let Some(hex) = value.strip_prefix('#') {
                        matches!(hex.len(), 3 | 4 | 6 | 8)
                            && hex.bytes().all(|b| b.is_ascii_hexdigit())
                    } else {
                        !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphabetic())
                    }
                }
                "color-scheme" => matches!(
                    value,
                    "light"
                        | "dark"
                        | "normal"
                        | "light dark"
                        | "dark light"
                        | "only light"
                        | "only dark"
                ),
                "min-width" => matches!(value, "0" | "0px"),
                "opacity" | "fill-opacity" | "stroke-opacity" => {
                    value.parse::<f32>().is_ok_and(|x| (0.0..=1.0).contains(&x))
                }
                _ => false,
            }
        })
}

// Keep every line for export, but only interpret images outside Markdown fences.
fn lines(markdown: &str) -> impl Iterator<Item = (&str, bool)> {
    let mut fence = None;
    markdown.lines().map(move |line| {
        let trimmed = line.trim();
        let prose = if let Some((ch, len)) = fence {
            if is_fence_close(trimmed, ch, len) {
                fence = None
            }
            false
        } else if let Some((ch, len, _)) = parse_fence_open(trimmed) {
            fence = Some((ch, len));
            false
        } else {
            true
        };
        (line, prose)
    })
}

fn validate(bytes: &[u8]) -> Result<&'static str, ServerError> {
    if bytes.is_empty() || bytes.len() > 1_400_000 {
        return Err(invalid());
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let mut rdr = png::Decoder::new(std::io::Cursor::new(bytes))
            .read_info()
            .map_err(|_| invalid())?;
        let n = rdr
            .output_buffer_size()
            .filter(|v| *v <= 32_000_000)
            .ok_or_else(invalid)?;
        if rdr.info().animation_control.is_some()
            || rdr.info().width > 8192
            || rdr.info().height > 8192
        {
            return Err(invalid());
        }
        rdr.next_frame(&mut vec![0; n]).map_err(|_| invalid())?;
        rdr.finish().map_err(|_| invalid())?;
        return Ok("image/png");
    }
    use quick_xml::{Reader, events::Event};
    let mut reader = Reader::from_str(std::str::from_utf8(bytes).map_err(|_| invalid())?);
    let mut depth = 0;
    let mut root = false;
    loop {
        let event = reader.read_event().map_err(|_| invalid())?;
        match &event {
            Event::Start(el) | Event::Empty(el) => {
                let name = el.name();
                let tag = std::str::from_utf8(name.as_ref()).map_err(|_| invalid())?;
                if depth == 0 {
                    if root || tag != "svg" {
                        return Err(invalid());
                    }
                    root = true
                }
                if !matches!(
                    tag,
                    "svg"
                        | "defs"
                        | "g"
                        | "path"
                        | "circle"
                        | "rect"
                        | "line"
                        | "ellipse"
                        | "marker"
                        | "text"
                        | "tspan"
                        | "polygon"
                        | "polyline"
                        | "title"
                        | "desc"
                ) {
                    return Err(invalid());
                }
                for attr in el.attributes() {
                    let a = attr.map_err(|_| invalid())?;
                    let key = std::str::from_utf8(a.key.as_ref()).map_err(|_| invalid())?;
                    let val = std::str::from_utf8(&a.value).map_err(|_| invalid())?;
                    if !matches!(
                        key,
                        "xmlns"
                            | "aria-label"
                            | "aria-labelledby"
                            | "role"
                            | "id"
                            | "viewBox"
                            | "x"
                            | "y"
                            | "x1"
                            | "x2"
                            | "y1"
                            | "y2"
                            | "width"
                            | "height"
                            | "rx"
                            | "ry"
                            | "cx"
                            | "cy"
                            | "r"
                            | "d"
                            | "points"
                            | "transform"
                            | "opacity"
                            | "stroke"
                            | "fill"
                            | "font-family"
                            | "font-size"
                            | "font-weight"
                            | "letter-spacing"
                            | "text-anchor"
                            | "markerHeight"
                            | "markerWidth"
                            | "marker-end"
                            | "refX"
                            | "refY"
                            | "orient"
                            | "stroke-linejoin"
                            | "stroke-linecap"
                            | "stroke-miterlimit"
                            | "fill-opacity"
                            | "fill-rule"
                            | "preserveAspectRatio"
                            | "stroke-dashoffset"
                            | "stroke-opacity"
                            | "stroke-width"
                            | "stroke-dasharray"
                            | "style"
                    ) {
                        return Err(invalid());
                    }
                    if key == "xmlns" && val != "http://www.w3.org/2000/svg"
                        || key == "style" && !safe_style(val)
                    {
                        return Err(invalid());
                    }
                    if val.contains(['\\', '&', '<', '@'])
                        || val.contains("/*")
                        || val.to_ascii_lowercase().contains("url")
                            && !val
                                .strip_prefix("url(#")
                                .and_then(|s| s.strip_suffix(')'))
                                .is_some_and(|id| {
                                    id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                                })
                    {
                        return Err(invalid());
                    }
                }
                if matches!(event, Event::Start(_)) {
                    depth += 1;
                    if depth > 64 {
                        return Err(invalid());
                    }
                }
            }
            Event::End(_) => depth -= 1,
            Event::Text(t) if depth > 0 || t.iter().all(u8::is_ascii_whitespace) => {}
            Event::GeneralRef(r)
                if matches!(r.as_ref(), b"amp" | b"lt" | b"gt" | b"apos" | b"quot")
                    || matches!(
                        r.resolve_char_ref(),
                        Ok(Some(
                            '\t'
                            | '\n'
                            | '\r'
                            | ' '..='\u{D7FF}'
                            | '\u{E000}'..='\u{FFFD}'
                            | '\u{10000}'..='\u{10FFFF}',
                        ))
                    ) => {}
            Event::Comment(_) => {}
            Event::Eof if root && depth == 0 => break,
            _ => return Err(invalid()),
        }
    }
    Ok("image/svg+xml")
}

#[derive(Deserialize)]
pub(super) struct Upload {
    project_id: ProjectId,
    doc_id: DocId,
    title: String,
    by: String,
    content_base64: String,
}
pub(super) async fn upload(
    State(state): State<HubState>,
    Json(req): Json<Upload>,
) -> Result<Json<ApiEnvelope<Asset>>, ServerError> {
    let bytes = STANDARD.decode(req.content_base64).map_err(|_| invalid())?;
    let mime = validate(&bytes)?;
    let sha = digest(&bytes);
    if req.title.trim().is_empty() || req.by.trim().is_empty() {
        return Err(bad("title and by required"));
    }
    let (pid, _, _, asset) =
        state.commit_project_mutation_with_files(&req.project_id, |pid, ds, seq, ts| {
            if !ds
                .docs
                .iter()
                .any(|d| d.id == req.doc_id && &d.project_id == pid)
            {
                return Err(bad("unknown document"));
            }
            if let Some(a) = ds.assets.iter().find(|a| a.id.as_str() == sha) {
                return Ok((vec![], vec![], a.clone()));
            }
            let asset = Asset {
                id: AssetId::new(&sha),
                project_id: pid.clone(),
                kind: AssetKind::Diagram,
                target: AssetTarget::Doc(req.doc_id),
                title: req.title,
                path: format!("assets/{sha}"),
                sha256: sha.clone(),
                mime_type: Some(mime.into()),
                bytes: Some(bytes.len() as u64),
                created_by: Some(req.by.clone()),
                created_at: Some(ts.clone()),
                archived_at: None,
                extra: Default::default(),
            };
            let record =
                EventRecord::from_entity(seq + 1, ts, &req.by, &sha, EntityKind::Asset, &asset)?;
            ds.assets.push(asset.clone());
            let file = PendingFileWrite {
                relative_path: asset.path.clone().into(),
                content: bytes,
            };
            Ok((vec![record], vec![file], asset))
        })?;
    Ok(Json(state.envelope(Some(pid), asset)))
}

fn read(handle: &ProjectHandle, sha: &str) -> Result<(String, Vec<u8>), ServerError> {
    let a = handle
        .dataset
        .assets
        .iter()
        .find(|a| {
            a.id.as_str() == sha
                && a.sha256 == sha
                && a.path == format!("assets/{sha}")
                && a.kind == AssetKind::Diagram
                && a.archived_at.is_none()
        })
        .ok_or_else(|| ServerError::NotFound("figure".into()))?;
    let canon_base = fs::canonicalize(&handle.project_dir)
        .map_err(|_| ServerError::NotFound("figure".into()))?;
    let canon_file = fs::canonicalize(handle.project_dir.join(&a.path))
        .map_err(|_| ServerError::NotFound("figure".into()))?;
    if !canon_file.starts_with(&canon_base) || !canon_file.is_file() {
        return Err(ServerError::NotFound("figure".into()));
    }
    let bytes = fs::read(canon_file)?;
    if digest(&bytes) != sha {
        return Err(bad("figure digest mismatch"));
    }
    Ok((a.mime_type.clone().ok_or_else(invalid)?, bytes))
}
pub(super) async fn content(
    State(state): State<HubState>,
    AxumPath(sha): AxumPath<String>,
    Query(q): Query<ScopeParams>,
) -> Result<Response, ServerError> {
    let entry = state.find_project_entry(&ProjectId::new(
        q.filter().ok_or_else(|| bad("project required"))?,
    ))?;
    let h = entry.inner.read().map_err(|_| invalid())?;
    let (mime, bytes) = read(&h, &sha)?;
    Ok((
        [
            (header::CONTENT_TYPE, mime.as_str()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; sandbox",
            ),
            (header::CACHE_CONTROL, "private,max-age=31536000,immutable"),
        ],
        bytes,
    )
        .into_response())
}
pub fn check(ds: &DataSet, req: &RegisterDocRequest) -> Result<(), ServerError> {
    if let Some(body) = &req.content_markdown {
        for (l, _) in lines(body)
            .filter(|(l, prose)| *prose && l.trim().starts_with("![") && l.contains("](asset:"))
        {
            let (sha, _, _) =
                parse(l).ok_or_else(|| bad("supply a digest, alt text and caption"))?;
            if !ds.assets.iter().any(|a| {
                a.project_id == req.project_id
                    && a.id.as_str() == sha
                    && a.sha256 == sha
                    && a.kind == AssetKind::Diagram
                    && a.archived_at.is_none()
            }) {
                return Err(bad("figure missing from project"));
            }
        }
    }
    Ok(())
}
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
pub(super) async fn export(
    State(state): State<HubState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<ScopeParams>,
) -> Result<Response, ServerError> {
    let entry = state.find_project_entry(&ProjectId::new(
        q.filter().ok_or_else(|| bad("project required"))?,
    ))?;
    let h = entry.inner.read().map_err(|_| invalid())?;
    let view = build_doc_content_view(&h.dataset, &DocId::new(id), Some(&h.project_dir))
        .ok_or_else(|| ServerError::NotFound("doc".into()))?;
    let md = view
        .content_markdown
        .ok_or_else(|| bad("no local markdown"))?;
    let mut html = format!(
        "<!doctype html><meta charset=utf-8><title>{}</title><style>body{{white-space:pre-wrap;max-width:60rem;margin:auto;font:18px system-ui}}img{{max-width:100%}}</style>",
        escape(&view.doc.title)
    );
    for (line, prose) in lines(&md) {
        if prose && let Some((sha, alt, caption)) = parse(line) {
            let (mime, bytes) = read(&h, sha)?;
            html.push_str(&format!("<figure><img src=\"data:{mime};base64,{}\" alt=\"{}\"><figcaption>{}</figcaption></figure>",STANDARD.encode(bytes),escape(alt),escape(caption)));
        } else {
            html.push_str(&escape(line))
        }
        html.push('\n');
        if html.len() > 32_000_000 {
            return Err(bad("export too large"));
        }
    }
    Ok((
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=hub-document.html",
            ),
        ],
        html,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_static_svg() {
        let svg=br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"
          preserveAspectRatio="xMidYMid meet" style="background: #ffffff; color-scheme: light dark;">
          <path d="M0 0L5 5" stroke-linecap="round" fill-opacity="0.5" stroke-miterlimit="4"/>
          <text>&#8212; &#x2014; &amp;</text></svg>"##;
        assert_eq!(validate(svg).unwrap(), "image/svg+xml");
        for bad in [
            r#"<svg style="background:url(https://example.org/x)"/>"#,
            r#"<svg style="background:white;position:fixed"/>"#,
            r#"<svg><image href="remote"/></svg>"#,
            r#"<svg><text>&#0;</text></svg>"#,
        ] {
            assert!(validate(bad.as_bytes()).is_err());
        }
    }
    #[test]
    fn nested_and_unclosed_fences_are_literal() {
        let body = "~~~~markdown\n~~~\ninside\n```\n~~~~\noutside\n```\ninside";
        assert_eq!(
            lines(body)
                .filter_map(|(line, p)| p.then_some(line))
                .collect::<Vec<_>>(),
            ["outside"]
        );
    }
    #[test]
    fn validate_complete_png_and_static_xml() {
        let mut data = Vec::new();
        let encoder = png::Encoder::new(&mut data, 1, 1);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[0]).unwrap();
        writer.finish().unwrap();
        assert_eq!(validate(&data).unwrap(), "image/png");
        assert!(validate(&data[..20]).is_err());
        for svg in [
            r#"<svg><script/></svg>"#,
            r#"<svg><rect onclick="do()"/></svg>"#,
            r#"<svg><g fill="url(https://example.org)"/></svg>"#,
            r#"<svg><foreignObject/></svg>"#,
        ] {
            assert!(validate(svg.as_bytes()).is_err());
        }
    }
}
