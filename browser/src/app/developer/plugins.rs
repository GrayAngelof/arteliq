use super::*;

fn permissions(d: &V, row: &V) -> String {
    a(&row["permissions"])
        .iter()
        .map(|k| h(d["permissions"][t(k)].as_str().unwrap_or(t(k))))
        .collect::<Vec<_>>()
        .join(" · ")
}
pub fn show(d: &V) -> String {
    let mut out = if remote() {
        "<p>Управление доступно на компьютере, где запущен Arteliq.</p>".to_owned()
    } else {
        format!(
            r#"<section class="sheet"><h2>Добавить плагин</h2><p>Укажите локальный каталог или репозиторий с манифестом <code>arteliq-plugin.json</code>. После установки пакет нужно включить вручную.</p>
        <div class="catalog-tools"><input id="plugin-source" aria-label="Источник плагина" placeholder="Путь или адрес репозитория">{}</div><p role="status" id="plugin-message"></p></section>"#,
            action("plugin-install", "", "Установить", "primary")
        )
    };
    out.push_str("<div class=\"option-grid\">");
    for row in a(&d["plugins"]) {
        let id = t(&row["id"]);
        let builtin = row["kind"] == "builtin";
        let core = yes(&row["core"]);
        let enabled = yes(&row["enabled"]);
        let kind = if core {
            "Ядро"
        } else if builtin {
            "Встроенный"
        } else {
            "Пакет"
        };
        let status = if enabled {
            "Включён"
        } else {
            "Выключен"
        };
        out.push_str(&format!(r#"<section class="sheet"><div class="split-row"><h2>{}</h2><span class="quiet">{status}</span></div><div class="quiet">{kind} · {}</div>{}{}"#,
            e(&row["name"]),e(&row["version"]),para(&row["description"]),para(&row["error"])));
        if !a(&row["provides"]).is_empty() {
            out.push_str(&line(
                "Инструменты",
                &a(&row["provides"])
                    .iter()
                    .map(fmt)
                    .collect::<Vec<_>>()
                    .join(" · "),
            ))
        }
        if !builtin {
            out.push_str(&line("Разрешения", &permissions(d, row)));
            out.push_str(&details("Манифест", row))
        }
        if !remote() && !core && !row["error"].is_string() {
            out.push_str("<div class=\"flow option-actions\">");
            if enabled {
                out.push_str(&action("plugin-disable", id, "Выключить", ""))
            } else {
                out.push_str(&action("plugin-enable", id, "Включить", ""))
            }
            if !builtin {
                out.push_str(&action("plugin-update", id, "Обновить", ""));
                out.push_str(&action("plugin-remove", id, "Удалить", "ghost"))
            }
            out.push_str("</div>")
        }
        out.push_str("</section>");
    }
    out.push_str("</div>");
    out.push_str(&details("События расширений", &d["events"]));
    out
}
pub async fn click(name: &str, id: &str) -> Ui {
    if remote() {
        return Err("Управление плагинами доступно только локально".into());
    }
    let stamp = epoch();
    let result = if name == "plugin-install" {
        let source = value("plugin-source");
        if source.trim().is_empty() {
            focus("plugin-source");
            return Ok(());
        }
        text("plugin-message", "Проверяю пакет…");
        post("/api/plugins/install", json!({"source":source.trim()})).await
    } else {
        let d = data();
        let row = a(&d["plugins"])
            .iter()
            .find(|r| r["id"] == id)
            .ok_or("Плагин не найден")?;
        let verb = match name {
            "plugin-enable" if row["kind"] == "package" => {
                modal(
                    "Включить плагин?",
                    &format!(
                        r#"<p>Программа получит права пользователя Arteliq. Проверьте источник и запрошенные разрешения.</p>{}{}{}{}<div class="flow">{}{}</div>"#,
                        line("Название", &e(&row["name"])),
                        line("Источник", &e(&row["source"])),
                        line("Разрешения", &permissions(&d, row)),
                        line("SHA-256", &e(&row["sha256"])),
                        action("plugin-approve", id, "Доверяю и включаю", "primary"),
                        action("close", "", "Отмена", "")
                    ),
                );
                return Ok(());
            }
            "plugin-enable" | "plugin-approve" => "enable",
            "plugin-disable" => "disable",
            "plugin-remove" if confirm("Удалить установленный пакет?") => {
                "remove"
            }
            "plugin-update" if confirm("Обновить пакет из сохранённого источника?") => {
                "update"
            }
            _ => return Ok(()),
        };
        close();
        post(&format!("/api/plugins/{}/{verb}", enc(id)), json!({})).await
    };
    if stamp == epoch() {
        text("plugin-message", "");
        result?;
        toast("Изменения сохранены", false);
        refresh()
    }
    Ok(())
}
