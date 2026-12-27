use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
pub use serde_json::{Value as V, json};
pub fn h(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}
const PATH: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'?')
    .add(b'&')
    .add(b'+')
    .add(b'=')
    .add(b'\\')
    .add(b'\'')
    .add(b'<')
    .add(b'>')
    .add(b'`')
    .add(b':');
pub fn enc(s: &str) -> String {
    utf8_percent_encode(s, PATH).to_string()
}
pub fn dec(s: &str) -> String {
    percent_decode_str(s).decode_utf8_lossy().into_owned()
}
pub fn t(v: &V) -> &str {
    v.as_str().unwrap_or("")
}
pub fn e(v: &V) -> String {
    h(t(v))
}
pub fn n(v: &V) -> u64 {
    v.as_u64().unwrap_or(0)
}
pub fn val(v: &V) -> f64 {
    v.as_f64().unwrap_or(0.)
}
pub fn yes(v: &V) -> bool {
    v == true || v == 1
}
pub fn a(v: &V) -> &[V] {
    v.as_array().map_or(&[], Vec::as_slice)
}
pub fn fmt(s: &V) -> String {
    if s.is_string() {
        e(s)
    } else if s.is_null() {
        "—".into()
    } else {
        h(&s.to_string())
    }
}
pub fn limited(s: &str, max: usize) -> String {
    if let Some((i, _)) = s.char_indices().nth(max) {
        format!("{}…", s[..i].trim_end())
    } else {
        s.to_string()
    }
}
pub fn group(number: u64) -> String {
    let text = number.to_string();
    let mut out = String::new();
    for (i, c) in text.chars().enumerate() {
        if i > 0 && (text.len() - i).is_multiple_of(3) {
            out.push('\u{202f}')
        }
        out.push(c)
    }
    out
}
pub fn cash(v: &V) -> String {
    v.as_f64()
        .map(|x| format!("$ {x:.2}").replace('.', ","))
        .unwrap_or_else(|| "—".into())
}
pub fn human_size(size: u64) -> String {
    if size < 1024 {
        format!("{size} Б")
    } else if size < 1024 * 1024 {
        format!("{:.1} КБ", size as f64 / 1024.)
    } else {
        format!("{:.1} МБ", size as f64 / 1048576.)
    }
}
pub fn cases<'a>(n: u64, x: &'a str, y: &'a str, z: &'a str) -> &'a str {
    if (11..=14).contains(&(n % 100)) {
        z
    } else {
        match n % 10 {
            1 => x,
            2..=4 => y,
            _ => z,
        }
    }
}
pub fn ago(ts: &V, now: f64) -> String {
    let Some(time) = ts.as_f64() else {
        return String::new();
    };
    let diff = (now - time).max(0.) as u64;
    match diff {
        0..=59 => "только что".into(),
        60..=3599 => format!("{} мин назад", diff / 60),
        3600..=86399 => format!("{} ч назад", diff / 3600),
        _ => {
            let d = diff / 86400;
            format!("{d} {} назад", cases(d, "день", "дня", "дней"))
        }
    }
}
pub fn badge(status: &str) -> String {
    let (class, text) = match status {
        "done" | "completed" => ("done", "Готово"),
        "planning" => ("running", "Планирование"),
        "running" | "execution" => ("running", "В работе"),
        "review" => ("review", "На проверке"),
        "audit" => ("review", "Аудит цели"),
        "waiting_human" => ("blocked", "Нужно внимание"),
        "blocked" => ("blocked", "Блокировка"),
        "error" | "failed" => ("blocked", "Ошибка"),
        "stopped" => ("todo", "Остановлен"),
        "paused_budget" => ("blocked", "Лимит бюджета"),
        "paused" | "paused_limit" => ("todo", "На паузе"),
        "ready" => ("ready", "К работе"),
        "todo" => ("todo", "В очереди"),
        "new" | "created" => ("todo", "Создан"),
        "waiting_network" => ("todo", "Ожидание сети"),
        "" => ("todo", "Ожидание"),
        other => ("todo", other),
    };
    format!("<span class=\"state-pill {class}\">{}</span>", h(text))
}
pub fn action(name: &str, id: &str, title: &str, style: &str) -> String {
    format!(
        "<button type=\"button\" class=\"{}\" data-act=\"{}\" data-id=\"{}\">{}</button>",
        h(style),
        h(name),
        h(id),
        h(title)
    )
}
pub fn line(label: &str, value: &str) -> String {
    format!(
        "<div class=\"split-row data-row\"><span class=\"quiet\">{}</span><span>{value}</span></div>",
        h(label)
    )
}
pub fn details(title: &str, value: &V) -> String {
    format!(
        "<details class=\"fold\"><summary>{}</summary><pre class=\"pre\">{}</pre></details>",
        h(title),
        h(&serde_json::to_string_pretty(value).unwrap_or_default())
    )
}
pub fn checked(ok: bool) -> &'static str {
    if ok { " checked" } else { "" }
}
pub fn selected(ok: bool) -> &'static str {
    if ok { " selected" } else { "" }
}
pub fn field(id: &str, label: &str, value: &str, ty: &str) -> String {
    format!(
        r#"<label for="{id}" class="field-label">{}</label><input type="{ty}" id="{id}" value="{}">"#,
        h(label),
        h(value)
    )
}
pub fn screen(hash: &str) -> (&str, String) {
    let s = hash.trim_start_matches('#').trim_start_matches('/');
    let (page, arg) = s.split_once('/').unwrap_or((s, ""));
    let name = match page {
        "p" | "project" if !arg.is_empty() => "p",
        "new" | "providers" | "settings" | "failures" | "agents" | "skills" | "registry"
        | "plugins" | "evolution" => page,
        _ => "portfolio",
    };
    (name, dec(arg.split('/').next().unwrap_or("")))
}
pub fn title(page: &str) -> &'static str {
    match page {
        "p" => "Проект",
        "providers" => "Подключения",
        "settings" => "Настройки",
        "failures" => "Сбои",
        "agents" => "Воркеры",
        "skills" => "Навыки",
        "registry" => "Реестр харнессов",
        "plugins" => "Плагины",
        "evolution" => "Эволюция",
        _ => "Проекты",
    }
}
pub fn needs_attention(r: &V) -> bool {
    !a(&r["attention"]).is_empty()
        || matches!(
            t(&r["status"]),
            "waiting_human" | "paused_budget" | "blocked" | "error" | "failed"
        )
}
pub fn avatar(name: &str) -> String {
    let colour = name.chars().fold(0, |c, x| (c + (x as usize)) % 6) + 1;
    let letter = name
        .chars()
        .next()
        .unwrap_or('·')
        .to_uppercase()
        .to_string();
    format!(
        "<span class=\"face\" style=\"--tone:var(--av{colour})\">{}</span>",
        h(&letter)
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requests_visible_even_when_planning_produced_no_tasks() {
        assert!(needs_attention(
            &json!({"status":"waiting_human","attention":[]})
        ));
        assert!(!needs_attention(&json!({"status":"done","attention":[]})));
    }
    #[test]
    fn links_and_escaping() {
        let raw = "Открыть /?&+<x=\"'\">";
        assert_eq!(dec(&enc(raw)), raw);
        assert!(!h(raw).contains("<x"));
        assert_eq!(screen("#/p/%D0%A2").1, "Т");
        assert_eq!(screen("#/unknown").0, "portfolio");
    }
    #[test]
    fn russian_numbers() {
        assert_eq!(group(1000001), "1\u{202f}000\u{202f}001");
        assert_eq!(cases(112, "файл", "файла", "файлов"), "файлов");
        assert_eq!(cases(21, "файл", "файла", "файлов"), "файл");
        assert_eq!(cash(&V::Null), "—");
    }
}
