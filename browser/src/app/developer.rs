use super::*;
use std::collections::BTreeSet;

mod diagnostics;
mod plugins;

fn project_link(slug: &str, name: &str) -> String {
    format!(r##"<a href="#/p/{}">{}</a>"##, enc(slug), h(name))
}
fn ratio(v: &V) -> String {
    v.as_f64()
        .map_or_else(|| "—".into(), |x| format!("{:.1}%", x * 100.))
}
fn table(title: &str, labels: &[&str], rows: impl Iterator<Item = Vec<String>>) -> String {
    let head: String = labels
        .iter()
        .map(|s| format!("<th>{}</th>", h(s)))
        .collect();
    let mut out = format!(
        "<section class=\"sheet\"><h2>{}</h2><div class=\"table-pane\"><table><thead><tr>{head}</tr></thead><tbody>",
        h(title)
    );
    let mut count = 0;
    for row in rows {
        count += 1;
        out.push_str("<tr>");
        for col in row {
            out.push_str(&format!("<td>{col}</td>"))
        }
        out.push_str("</tr>")
    }
    out.push_str("</tbody></table></div>");
    if count == 0 {
        out.push_str("<p class=\"quiet\">Нет данных</p>")
    }
    out.push_str("</section>");
    out
}
fn analytics(d: &V) -> String {
    let mut out = String::from(
        r#"<p class="quiet">Прочерк означает, что данных недостаточно. Подписки без денежной оценки не учитываются как бесплатные вызовы.</p>"#,
    );
    out.push_str(&table(
        "Использование моделей",
        &[
            "Проект",
            "Токены",
            "Вызовы",
            "Дорогие вызовы",
            "Дорогие токены",
            "Токенов на задачу",
            "Эскалации",
            "Успех",
            "Лимит",
        ],
        a(&d["efficiency"]).iter().map(|r| {
            vec![
                project_link(t(&r["project"]), t(&r["name"])),
                group(n(&r["tokens"])),
                fmt(&r["calls"]),
                ratio(&r["expensive_call_share"]),
                ratio(&r["expensive_share"]),
                fmt(&r["tokens_per_done"]),
                ratio(&r["escalation_rate"]),
                ratio(&r["success_rate"]),
                if yes(&r["hit_limit"]) {
                    "Достигнут".into()
                } else if r["hours_to_limit"].is_number() {
                    format!("≈ {} ч", fmt(&r["hours_to_limit"]))
                } else {
                    "—".into()
                },
            ]
        }),
    ));
    for (key, title, first) in [
        ("by_model", "По моделям", "Модель"),
        ("by_role", "По ролям", "Роль"),
    ] {
        out.push_str(&table(
            title,
            &[
                first,
                "Воркеры",
                "Проекты",
                "Задачи",
                "Готово",
                "Сразу принято",
                "Возвраты",
                "Простои",
                "Токенов на задачу",
                "Цена за задачу",
            ],
            a(&d[key]).iter().map(|r| {
                vec![
                    e(&r["key"]),
                    fmt(&r["workers"]),
                    fmt(&r["projects"]),
                    fmt(&r["tasks"]),
                    fmt(&r["done"]),
                    ratio(&r["first_pass_rate"]),
                    fmt(&r["rejections"]),
                    ratio(&r["stall_rate"]),
                    fmt(&r["tokens_per_done"]),
                    cash(&r["cost_per_done"]),
                ]
            }),
        ))
    }
    out.push_str(&table(
        "Исполнители",
        &[
            "Имя",
            "Роль",
            "Проект",
            "Модель",
            "Готово",
            "Попытки",
            "Возвраты",
            "Вход",
            "Выход",
            "Стоимость",
        ],
        a(&d["workers"]).iter().map(|r| {
            vec![
                e(&r["name"]),
                e(&r["role"]),
                project_link(t(&r["project"]), t(&r["project_name"])),
                e(&r["model"]),
                format!("{} / {}", n(&r["done"]), n(&r["tasks"])),
                fmt(&r["runs"]),
                fmt(&r["rejections"]),
                group(n(&r["tokens_in"])),
                group(n(&r["tokens_out"])),
                cash(&r["cost_usd"]),
            ]
        }),
    ));
    out
}
fn catalog(rows: &V) -> String {
    let mut categories = BTreeSet::new();
    let mut features = BTreeSet::new();
    for row in a(rows) {
        categories.insert(t(&row["category"]));
        features.extend(a(&row["features"]).iter().map(t));
    }
    let options = |values: BTreeSet<&str>| {
        values
            .iter()
            .filter(|v| !v.is_empty())
            .map(|v| format!("<option>{}</option>", h(v)))
            .collect::<String>()
    };
    format!(
        r#"<div class="catalog-tools"><input type="search" id="registry-query" placeholder="Поиск по реестру" aria-label="Поиск по реестру">
    <select id="registry-cat" aria-label="Категория"><option value="">Все категории</option>{}</select>
    <select id="registry-feature" aria-label="Признак"><option value="">Все признаки</option>{}</select></div><div id="registry-list"></div>"#,
        options(categories),
        options(features)
    )
}
fn registry(limit: usize) {
    let query = value("registry-query").trim().to_lowercase();
    let cat = value("registry-cat");
    let feature = value("registry-feature");
    let result = with(|s| {
        let mut rows = a(&s.data)
            .iter()
            .filter(|v| {
                (cat.is_empty() || v["category"] == cat)
                    && (feature.is_empty() || a(&v["features"]).iter().any(|x| *x == feature))
                    && (query.is_empty()
                        || [&v["description"], &v["repo"]]
                            .iter()
                            .any(|s| t(s).to_lowercase().contains(&query)))
            })
            .collect::<Vec<_>>();
        rows.sort_by(|x, y| val(&y["relevance"]).total_cmp(&val(&x["relevance"])));
        let title = format!("Найдено {} из {}", rows.len(), a(&s.data).len());
        let mut output=table(&title,&["Репозиторий","Категория","Источники","Коммит","Признаки"],rows.iter().take(limit).map(|v|{
            let path=t(&v["repo"]);
            let repo=if let Some(name)=path.strip_prefix("closed:"){h(name)}
            else{format!(r#"<a target="_blank" rel="noopener noreferrer" href="https://github.com/{}">{}</a>"#,path.split('/').map(enc).collect::<Vec<_>>().join("/"),h(path))};
            let tags=a(&v["features"]).iter().map(e).collect::<Vec<_>>().join(" · ");
            vec![format!("{repo}<div class=\"quiet\">{}</div>",e(&v["description"])),e(&v["category"]),a(&v["sources"]).len().to_string(),h(&t(&v["last_commit"]).chars().take(10).collect::<String>()),tags]
        }));
        if rows.len() > limit {
            output.push_str(&action(
                "registry-more",
                &(limit + 100).to_string(),
                "Показать ещё",
                "option-actions",
            ))
        }
        output
    });
    let top = query_scroll(".table-pane");
    html("registry-list", &result);
    if limit > 100
        && let Some(pane) = query_element(".table-pane")
    {
        pane.set_scroll_top(top)
    }
}
fn query_element(sel: &str) -> Option<web_sys::Element> {
    crate::dom::query(sel)
}
fn query_scroll(sel: &str) -> i32 {
    query_element(sel).map_or(0, |e| e.scroll_top())
}
fn skills() {
    let q = value("skill-filter").to_lowercase();
    let html = with(|s| {
        table(
            "Общая библиотека",
            &[
                "Навык",
                "Категория",
                "Описание",
                "Источник",
                "Использований",
            ],
            a(&s.data)
                .iter()
                .filter(|v| {
                    ["name", "description", "category"]
                        .iter()
                        .any(|k| t(&v[*k]).to_lowercase().contains(&q))
                })
                .map(|v| {
                    vec![
                        action("skill", t(&v["name"]), t(&v["name"]), "ghost")
                            + if yes(&v["pinned"]) {
                                " · закреплён"
                            } else {
                                ""
                            },
                        e(&v["category"]),
                        e(&v["description"]),
                        e(&v["origin"]),
                        fmt(&v["use_count"]),
                    ]
                }),
        )
    });
    crate::dom::html("skills-list", &html)
}
fn evolution(d: &V) -> String {
    let mut out = String::new();
    for experiment in a(d) {
        let state = &experiment["state"];
        out.push_str(&format!(
            "<section class=\"sheet\"><h2>{}</h2>",
            e(&experiment["name"])
        ));
        if experiment["error"].is_string() {
            out.push_str(&para(&experiment["error"]))
        }
        if state["process"].is_object() {
            out.push_str(&line(
                "Процесс",
                if yes(&state["process"]["alive"]) {
                    "Активен"
                } else {
                    "Нет активности"
                },
            ))
        }
        for (k, label) in [
            ("generation", "Поколение"),
            ("branch", "Ветка"),
            ("status", "Статус"),
            ("champion", "Лучший результат"),
        ] {
            if !state[k].is_null() {
                out.push_str(&line(label, &fmt(&state[k])))
            }
        }
        out.push_str(&details("Состояние эксперимента", state));
        out.push_str(&details("Ветки", &experiment["branches"]));
        if !a(&experiment["ledger"]).is_empty() {
            out.push_str("<h3>Решения по кандидатам</h3>")
        }
        for x in a(&experiment["ledger"]).iter().rev() {
            let title = x["hypothesis"]["title"]
                .as_str()
                .or(x["branch"].as_str())
                .or(x["kind"].as_str())
                .unwrap_or("Запись");
            out.push_str(&format!(
                r#"<article class="ledger-block"><div class="split-row"><b>{}</b>{}</div>{}"#,
                h(title),
                if yes(&x["merged"]) {
                    badge("done")
                } else {
                    e(&x["decision"])
                },
                para(&x["reason"])
            ));
            if let Some(obj) = x["delta"].as_object() {
                for (k, v) in obj {
                    out.push_str(&line(k, &fmt(v)))
                }
            }
            if let Some(slug) = t(&x["implementation"]["project"])
                .split('/')
                .next_back()
                .filter(|v| !v.is_empty())
            {
                out.push_str(&project_link(slug, "Открыть проект"))
            }
            out.push_str(&details("Гипотеза, проверки и результаты", x));
            out.push_str("</article>")
        }
        if !a(&experiment["absorb"]).is_empty() {
            out.push_str(&details("Анализ других проектов", &experiment["absorb"]))
        }
        if !t(&experiment["diagnosis"]).is_empty() {
            out.push_str("<h3>Последняя диагностика</h3>");
            out.push_str(&para(&experiment["diagnosis"]))
        }
        out.push_str("</section>")
    }
    if out.is_empty() {
        out.push_str("<section class=\"sheet\"><h2>Экспериментов пока нет</h2><p>После первого запуска здесь появятся ветки, гипотезы, сравнения и решения по кандидатам.</p><code>arteliq evolve --help</code></section>")
    }
    out
}
fn para(x: &V) -> String {
    format!("<p class=\"plain-text\">{}</p>", e(x))
}
pub fn input(id: &str) {
    match id {
        "registry-query" | "registry-cat" | "registry-feature" => registry(100),
        "skill-filter" => skills(),
        _ => {}
    }
}
pub async fn load(stamp: u32, section: &str) -> Ui {
    let endpoint = match section {
        "failures" => "reports",
        "agents" => "analytics",
        "skills" | "plugins" | "evolution" | "registry" => section,
        _ => return Err("Неизвестный раздел".into()),
    };
    let d = get(&format!("/api/{endpoint}")).await?;
    if stamp != epoch() || with(|s| s.data == d && !s.last.is_empty()) {
        return Ok(());
    }
    let content=match section{
        "agents"=>analytics(&d),"registry"=>catalog(&d),
        "skills"=>r#"<input type="search" id="skill-filter" class="skill-filter" placeholder="Поиск навыков" aria-label="Поиск навыков"><div id="skills-list"></div>"#.into(),
        "evolution"=>evolution(&d),"plugins"=>plugins::show(&d),
        _=>diagnostics::reports(&d)
    };
    set_data(d);
    view(&format!(
        r#"<div class="wrap stack-gap"><div class="split-row"><div class="page-title">{}</div>{}</div>{content}</div>"#,
        title(section),
        action("retry", "", "Обновить", "")
    ));
    match section {
        "registry" => registry(100),
        "skills" => skills(),
        _ => {}
    }
    Ok(())
}
pub async fn click(name: &str, id: &str) -> Ui {
    let stamp = epoch();
    match name {
        "registry-more" => registry(id.parse().unwrap_or(100)),
        "skill" => {
            let d = get(&format!("/api/skills/{}", enc(id))).await?;
            if stamp == epoch() {
                modal(
                    id,
                    &format!(
                        "<pre class=\"pre\">{}</pre>{}",
                        e(&d["text"]),
                        details("Журнал использования", &d["ledger"])
                    ),
                )
            }
        }
        s if s.starts_with("plugin-") => plugins::click(name, id).await?,
        s if s.starts_with("report-") || s.starts_with("diagnose") => {
            diagnostics::click(name, id).await?
        }
        _ => {}
    }
    Ok(())
}
pub fn problem(id: &str) {
    diagnostics::open(id)
}
