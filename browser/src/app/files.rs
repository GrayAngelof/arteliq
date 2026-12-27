use super::*;
use crate::file_view as fv;
use std::collections::HashSet;

#[derive(Default)]
struct Viewer {
    items: V,
    file: V,
    selected: String,
    collapsed: HashSet<String>,
    raw: bool,
    order: Option<(usize, bool)>,
}
thread_local! {
    static VIEWER:RefCell<Viewer>=RefCell::new(Viewer::default());
    static REQUEST:Cell<u32>=const{Cell::new(0)};
}
fn request_id() -> u32 {
    REQUEST.set(REQUEST.get().wrapping_add(1));
    REQUEST.get()
}
pub fn select(path: &str) {
    VIEWER
        .with_borrow_mut(|s| s.selected = path.strip_prefix("shared/").unwrap_or(path).to_string());
}
pub fn reset() {
    request_id();
    VIEWER.replace(Viewer::default());
}
pub async fn mount(stamp: u32) -> Ui {
    let id = request_id();
    html(
        "file-area",
        &format!(
            r#"<div class="sheet file-box"><div class="split-row"><h2>Файлы проекта</h2><div class="flow">{}<a download href="{}">Скачать ZIP ↓</a></div></div>
        <div id="file-truncated" class="quiet"></div>
        <div class="file-grid"><aside><input id="file-query" aria-label="Поиск файлов" type="search" placeholder="Имя файла">
        <div id="file-tree">Загрузка…</div></aside><section id="file-preview" aria-label="Содержимое файла"></section></div></div>"#,
            action("file-reload", "", "Обновить", ""),
            project_api("/archive")
        ),
    );
    let r = get(&project_api("/tree")).await;
    if stamp != epoch() || REQUEST.get() != id || by("file-area").is_none() {
        return Ok(());
    }
    let items = match r {
        Ok(v) => v,
        Err(msg) => {
            text("file-tree", &msg);
            return Ok(());
        }
    };
    if yes(&items["truncated"]) {
        text(
            "file-truncated",
            "Показана часть файлов. Полный список доступен в папке проекта.",
        )
    }
    let path = VIEWER.with_borrow_mut(|s| {
        s.items = items;
        let items = a(&s.items["items"]);
        if items.iter().any(|v| v["path"] == s.selected) {
            Some(s.selected.clone())
        } else {
            fv::preferred(items).map(str::to_owned)
        }
    });
    search();
    if let Some(file) = path {
        open(&file).await?
    } else {
        text(
            "file-preview",
            "Результаты появятся по мере выполнения задач.",
        )
    }
    Ok(())
}
fn show() {
    let body = VIEWER.with_borrow(|s| fv::show(&project_api(""), &s.file, s.raw, s.order));
    html("file-preview", &body)
}
async fn open(path: &str) -> Ui {
    let id = request_id();
    let stamp = epoch();
    VIEWER.with_borrow_mut(|s| {
        s.selected = path.to_string();
        s.order = None;
        s.raw = false;
        s.file = V::Null
    });
    search();
    text("file-preview", "Открываю файл…");
    let r = get(&project_api(&format!("/file?path={}", enc(path)))).await;
    if id != REQUEST.get() || stamp != epoch() || by("file-area").is_none() {
        return Ok(());
    }
    match r {
        Ok(file) => {
            VIEWER.with_borrow_mut(|s| s.file = file);
            show()
        }
        Err(msg) => text("file-preview", &msg),
    }
    Ok(())
}
pub fn search() {
    let q = value("file-query");
    let items =
        VIEWER.with_borrow(|s| fv::tree(a(&s.items["items"]), &s.selected, &s.collapsed, &q));
    html("file-tree", &items)
}
pub async fn click(name: &str, id: &str) -> Ui {
    match name {
        "file-reload" => mount(epoch()).await?,
        "file-open" => open(id).await?,
        "file-folder" => {
            VIEWER.with_borrow_mut(|s| {
                if !s.collapsed.remove(id) {
                    s.collapsed.insert(id.into());
                }
            });
            search()
        }
        "file-toggle" => {
            VIEWER.with_borrow_mut(|s| s.raw = !s.raw);
            show()
        }
        "file-copy" => {
            let source = VIEWER.with_borrow(|s| t(&s.file["text"]).to_owned());
            copy(&source).await?
        }
        "file-sort" => {
            if let Ok(col) = id.parse::<usize>() {
                VIEWER.with_borrow_mut(|s| s.order = Some((col, s.order == Some((col, false)))));
                show()
            }
        }
        _ => {}
    }
    Ok(())
}
