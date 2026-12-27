//! Files are user-controlled. Never insert raw HTML, CSS, or model output into
//! the dashboard. HTML previews are served separately to an opaque origin.
use crate::common::*;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, html::push_html};
use std::collections::HashSet;

pub fn markdown(source: &str) -> String {
    let mut html = String::new();
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut link = false;
    let events = Parser::new_ext(source, opts).filter_map(|event| match event {
        Event::Html(x) | Event::InlineHtml(x) => Some(Event::Text(x)),
        Event::Start(Tag::Image { .. }) | Event::End(TagEnd::Image) => None,
        Event::Start(Tag::Link { dest_url, .. }) => {
            link = ["https://", "http://", "mailto:"]
                .iter()
                .any(|p| dest_url.starts_with(p));
            if !link {
                return None;
            }
            Some(Event::InlineHtml(
                format!(
                    r#"<a href="{}" target="_blank" rel="noreferrer noopener">"#,
                    h(&dest_url)
                )
                .into(),
            ))
        }
        Event::End(TagEnd::Link) => link.then_some(Event::InlineHtml("</a>".into())),
        other => Some(other),
    });
    push_html(&mut html, events);
    format!(r#"<div class="readme">{html}</div>"#)
}
pub fn preview_path(api: &str, path: &str, token: &str) -> Option<String> {
    if path
        .split('/')
        .any(|k| matches!(k, "." | ".." | "") || k.contains('\\'))
    {
        return None;
    }
    let prefix = if token.is_empty() {
        String::new()
    } else {
        format!("@{}/", enc(token))
    };
    let path = path.split('/').map(enc).collect::<Vec<_>>().join("/");
    Some(format!("{api}/preview/{prefix}{path}"))
}
pub fn preferred(items: &[V]) -> Option<&str> {
    let files = items
        .iter()
        .filter(|x| !yes(&x["dir"]))
        .map(|x| t(&x["path"]));
    files.min_by_key(|p| {
        let low = p.to_ascii_lowercase();
        (
            match low.rsplit('/').next().unwrap_or("") {
                "index.html" | "index.htm" => 0,
                "readme.md" => 1,
                _ if low.ends_with(".html") => 2,
                _ => 3,
            },
            p.matches('/').count(),
        )
    })
}
pub fn tree(items: &[V], selected: &str, collapsed: &HashSet<String>, query: &str) -> String {
    let q = query.trim().to_lowercase();
    let mut paths = items
        .iter()
        .filter(|x| {
            let path = t(&x["path"]);
            if !q.is_empty() {
                return !yes(&x["dir"]) && path.to_lowercase().contains(&q);
            }
            !path
                .match_indices('/')
                .any(|(i, _)| collapsed.contains(&path[..i]))
        })
        .collect::<Vec<_>>();
    paths.sort_by_key(|x| t(&x["path"]));
    let mut html = String::new();
    for item in paths {
        let path = t(&item["path"]);
        let label = if q.is_empty() {
            path.rsplit('/').next().unwrap_or(path)
        } else {
            path
        };
        let pad = if q.is_empty() {
            path.matches('/').count().min(6) * 11
        } else {
            0
        };
        let (kind, icon, note, extra) = if yes(&item["dir"]) {
            let open = !collapsed.contains(path) && !yes(&item["collapsed"]);
            (
                "folder",
                if open { "▾" } else { "▸" },
                "".into(),
                if yes(&item["collapsed"]) {
                    "disabled title=\"Служебная папка\"".into()
                } else {
                    format!("aria-expanded=\"{open}\"")
                },
            )
        } else {
            (
                "open",
                if yes(&item["changed"]) { "●" } else { "·" },
                human_size(n(&item["size"])),
                format!("aria-pressed=\"{}\"", selected == path),
            )
        };
        html.push_str(&format!(r#"<button type="button" class="file-item" data-act="file-{kind}" data-id="{}" style="padding-left:{}px" {extra}><span aria-hidden="true">{icon}</span><span>{}</span><small>{note}</small></button>"#,h(path),pad+6,h(label)));
    }
    if html.is_empty() {
        "<p class=\"quiet\">Нет файлов</p>".into()
    } else {
        html
    }
}
fn table(v: &V, order: Option<(usize, bool)>) -> String {
    let mut rows = a(&v["rows"]).iter().collect::<Vec<_>>();
    if let Some((col, desc)) = order {
        rows.sort_by(|x, y| {
            let (l, r) = (t(&x[col]), t(&y[col]));
            let cmp = match (l.parse::<f64>(), r.parse::<f64>()) {
                (Ok(p), Ok(q)) => p.total_cmp(&q),
                _ => l.cmp(r),
            };
            if desc { cmp.reverse() } else { cmp }
        })
    }
    let head = a(&v["header"]);
    let mut out = format!(
        "<p class=\"quiet\">Показано {} из {} строк</p><div class=\"table-pane\"><table><thead><tr>",
        rows.len(),
        n(&v["total_rows"])
    );
    for (index, col) in head.iter().enumerate() {
        let arrow = match order {
            Some((i, true)) if i == index => " ↓",
            Some((i, false)) if i == index => " ↑",
            _ => "",
        };
        out.push_str(&format!(
            "<th>{}</th>",
            action(
                "file-sort",
                &index.to_string(),
                &format!("{}{arrow}", t(col)),
                "ghost"
            )
        ));
    }
    out.push_str("</tr></thead><tbody>");
    for row in rows {
        out.push_str("<tr>");
        for i in 0..head.len() {
            out.push_str(&format!("<td>{}</td>", e(&row[i])))
        }
        out.push_str("</tr>")
    }
    out.push_str("</tbody></table></div>");
    out
}
fn json_node(v: &V, depth: usize, budget: &mut usize) -> String {
    if *budget == 0 {
        return String::new();
    }
    *budget -= 1;
    if !v.is_object() && !v.is_array() {
        return format!("<code>{}</code>", h(&v.to_string()));
    }
    let len = v.as_object().map_or_else(|| a(v).len(), |m| m.len());
    let mut output = format!(
        r#"<details class="json-level"{}><summary>{} · {len}</summary>"#,
        if depth < 2 { " open" } else { "" },
        if v.is_object() {
            "Объект"
        } else {
            "Массив"
        }
    );
    let rows = v
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), v))
        .chain(a(v).iter().enumerate().map(|(i, v)| (i.to_string(), v)));
    for (key, value) in rows {
        if *budget == 0 || depth > 25 {
            output.push_str("<p class=\"quiet\">Продолжение доступно в исходном файле</p>");
            break;
        }
        output.push_str(&format!(
            "<div><b>{}</b> {}</div>",
            h(&key),
            json_node(value, depth + 1, budget)
        ));
    }
    output.push_str("</details>");
    output
}
fn source(raw: &str) -> String {
    let mut out = String::from(r#"<pre class="source-code"><code>"#);
    if raw.lines().take(4001).count() > 4000 {
        out.push_str(&h(raw))
    } else {
        for (i, line) in raw.lines().enumerate() {
            out.push_str(&format!(
                "<span class=\"line-number\" aria-hidden=\"true\">{}</span>{}\n",
                i + 1,
                h(line)
            ));
        }
    }
    out.push_str("</code></pre>");
    out
}
pub fn show(api: &str, v: &V, raw: bool, sort: Option<(usize, bool)>) -> String {
    let kind = t(&v["kind"]);
    let path = t(&v["path"]);
    let link = format!("{api}/raw?path={}", enc(path));
    let mut buttons = String::new();
    if matches!(kind, "markdown" | "html" | "json") {
        buttons.push_str(&action(
            "file-toggle",
            "",
            if raw {
                "Просмотр"
            } else {
                "Исходник"
            },
            "",
        ))
    }
    if v["text"].is_string() {
        buttons.push_str(&action("file-copy", "", "Копировать", "ghost"))
    }
    let text = t(&v["text"]);
    let preview = match kind {
        _ if raw => source(text),
        "image" => format!(
            r#"<img class="media-frame" src="{link}" alt="{}">"#,
            h(path)
        ),
        "video" => format!(
            r#"<video controls class="media-frame" playsinline preload="metadata" src="{link}"></video>"#
        ),
        "pdf" => {
            format!(r#"<iframe class="preview-frame" title="Документ PDF" src="{link}"></iframe>"#)
        }
        "html" => match preview_path(api, path, t(&v["preview_token"])) {
            Some(url) => format!(
                r#"<iframe class="preview-frame" sandbox="allow-scripts" referrerpolicy="no-referrer" src="{}" title="Веб-страница проекта"></iframe>"#,
                h(&url)
            ),
            None => source(text),
        },
        "csv" => table(v, sort),
        "markdown" => markdown(text),
        "json" => match serde_json::from_str::<V>(text) {
            Ok(value) => json_node(&value, 0, &mut 4000),
            Err(_) => source(text),
        },
        "toolarge" | "binary" => "<p>Для просмотра скачайте файл.</p>".to_owned(),
        _ => source(text),
    };
    format!(
        r#"<div class="split-row file-head"><b>{} <small class="quiet">{}</small></b><div class="flow">{buttons}<a download href="{link}&amp;download=1">Скачать ↓</a></div></div><div class="preview-slot">{}{preview}</div>"#,
        h(path),
        human_size(n(&v["size"])),
        e(&v["note"])
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn markdown_disables_active_content_and_tracking() {
        let out = markdown(
            "**bold** <script>bad()</script>\n\n[x](javascript:alert(2)) ![tracker](https://x/a) [link](https://example.org)",
        );
        for part in ["<script", "javascript:", "<img", "https://x/a"] {
            assert!(!out.contains(part), "{part} in {out}")
        }
        assert!(
            out.contains("<strong>bold</strong>") && out.contains("href=\"https://example.org\"")
        );
    }
    #[test]
    fn frame_is_opaque_and_path_is_escaped() {
        let html = show(
            "/api/projects/p",
            &json!({"path":"a/b #.html","preview_token":"abc.2","kind":"html","text":"<script>bad()</script>"}),
            false,
            None,
        );
        assert!(html.contains("/preview/@abc.2/a/b%20%23.html"));
        assert!(html.contains("sandbox=\"allow-scripts\""));
        assert!(!html.contains("same-origin") && !html.contains("<script"));
        assert_eq!(preview_path("/api", "../sw.js", "a"), None)
    }
    #[test]
    fn filtering_does_not_lose_selected_file() {
        let rows = json!([{"path":"docs","dir":true},{"path":"docs/a.rs"},{"path":"index.html"}]);
        assert_eq!(preferred(a(&rows)), Some("index.html"));
        let c = HashSet::from(["docs".into()]);
        assert!(!tree(a(&rows), "", &c, "").contains("a.rs"));
        assert!(tree(a(&rows), "docs/a.rs", &c, "A.RS").contains("aria-pressed=\"true\""));
    }
    #[test]
    fn csv_sorts_numbers_and_escapes_values() {
        let v = json!({"header":["x","y"],"rows":[["10","<img>"],["2","no"]]});
        let out = table(&v, Some((0, false)));
        assert!(out.find("<td>2") < out.find("<td>10"));
        assert!(out.contains("&lt;img&gt;"));
    }
}
