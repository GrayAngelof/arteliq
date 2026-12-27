#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticket {
    pub id: String,
    pub title: String,
}

pub fn create(id: impl ToString, title: &str) -> Ticket {
    Ticket {
        id: id.to_string(),
        title: title.to_owned(),
    }
}

pub fn import_csv(_text: &str) -> Result<Vec<Ticket>, String> {
    Err("Import is not implemented".to_owned())
}

fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\0'..='\u{1f}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}
impl Ticket {
    pub fn json(&self) -> String {
        format!(
            r#"{{"id":{},"title":{}}}"#,
            quoted(&self.id),
            quoted(&self.title)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn create_keeps_spaces() {
        assert_eq!(create(7, " X ").json(), r#"{"id":"7","title":" X "}"#);
    }
    #[test]
    fn import_one() {
        assert_eq!(
            import_csv("id,title\n1,Example").unwrap(),
            [create(1, "Example")]
        );
    }
}
