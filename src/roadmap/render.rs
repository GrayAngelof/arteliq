use super::*;
use std::fmt::Write;
fn html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
fn md(s: &str) -> String {
    html(s)
        .replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace(['\r', '\n'], " ")
        .replace('[', "\\[")
        .replace('`', "\\`")
}
fn label(it: &Json) -> &str {
    match string(&it["status"]) {
        "planned" => "план",
        "partial" => "частично",
        "in_progress" => "в работе",
        "done" => "готово",
        "blocked" => "нужна помощь",
        s => s,
    }
}
impl Roadmap {
    fn groups(&self) -> Vec<(String, Vec<&Json>)> {
        let mut groups = vec![("Опоры".to_string(), self.pillars().iter().collect())];
        let mut waves: BTreeMap<u64, Vec<&Json>> = BTreeMap::new();
        for it in self.items() {
            waves.entry(number(&it["wave"])).or_default().push(it)
        }
        for (n, items) in waves {
            let heading = self.data["waves"][n.to_string()]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Этап {n}"));
            groups.push((heading, items))
        }
        groups
    }
    pub fn markdown(&self) -> Result<String> {
        let mut out = String::from(
            "# Дорожная карта Arteliq\n\nИсточник плана — `roadmap.yaml`. Команда `arteliq roadmap render` обновляет этот файл. Статусы отражают решения по плану. Для проверки конкретной версии см. протоколы CI и журнал экспериментов.\n\nПункты `design` требуют инженерного решения. Для задач `evolve` доступен измеряемый эксперимент в отдельной ветке.\n",
        );
        for (title, items) in self.groups() {
            let done = items.iter().filter(|it| it["status"] == "done").count();
            writeln!(
                &mut out,
                "\n## {} · {done}/{}\n\n| Код | Задача | Источник | Режим | Статус |\n|---|---|---|---|---|",
                md(&title),
                items.len()
            )?;
            for it in items {
                let source = &it["source"];
                let mut status = md(label(it));
                if let Some(note) = it["result"].as_str() {
                    status.push_str(" — ");
                    status.push_str(&md(note))
                }
                writeln!(
                    &mut out,
                    "| {} | {} | {} {} | {} | {status} |",
                    md(title_id(it)),
                    md(string(&it["title"])),
                    md(string(&source["harness"])),
                    md(string(&source["repo"])),
                    md(it["mode"].as_str().unwrap_or("pillar"))
                )?;
            }
        }
        let studied = yaml(&self.repo, "studied.yaml")?;
        if !array(&studied).is_empty() {
            out.push_str("\n## Изученные проекты\n\n| Репозиторий | Лицензия | Добавленные пункты |\n|---|---|---|\n");
            for s in array(&studied) {
                writeln!(
                    &mut out,
                    "| {} | {} | {} |",
                    md(string(&s["repo"])),
                    md(string(&s["license"])),
                    md(&strings(&s["added"]).join(", "))
                )?;
            }
        }
        Ok(out)
    }
    pub fn html(&self) -> Result<String> {
        let mut out = String::from(
            r#"<!doctype html><html lang="ru"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Arteliq · План разработки</title>
<style>body{font:16px/1.55 system-ui;background:#faf8f4;color:#22282a;margin:36px auto;padding:0 5%;max-width:1060px}header{font-weight:700;color:#9b4527}h1{font-size:clamp(32px,6vw,58px);letter-spacing:-.04em;margin:.3em 0}p{max-width:70ch}summary{cursor:pointer;font-size:1.12rem;font-weight:650;padding:1em 0}details{border-bottom:1px solid #d6d0c7}article{border-top:1px solid #e3ded8;padding:14px 0;display:grid;grid-template-columns:minmax(130px,1fr) 3fr 110px;gap:16px;overflow-wrap:anywhere}aside,small{display:block;color:#646265;font-size:.85rem}b{font-weight:600;color:#914525}section{margin-top:40px}progress{accent-color:#994c2f;width:100%}em{font-style:normal;color:#3a6649}a{color:inherit}@media(max-width:620px){article{display:block}article>*{margin:.25em 0}}</style>
<header>ARTELIQ / ПЛАН РАЗРАБОТКИ</header><h1>Дорожная карта</h1>"#,
        );
        let done = self
            .items()
            .iter()
            .filter(|it| it["status"] == "done")
            .count();
        writeln!(
            &mut out,
            "<p>В плане отмечено готовыми {done} из {} пунктов. Для проверки конкретной версии смотрите протоколы CI и журнал экспериментов.</p><progress value=\"{done}\" max=\"{}\"></progress><section>",
            self.items().len(),
            self.items().len().max(1)
        )?;
        for (title, items) in self.groups() {
            let done = items.iter().filter(|it| it["status"] == "done").count();
            writeln!(
                &mut out,
                "<details><summary>{} · {done}/{}</summary>",
                html(&title),
                items.len()
            )?;
            for it in items {
                let f = |s: &Json| html(string(s));
                let src = &it["source"];
                writeln!(
                    &mut out,
                    "<article><aside>{}<small>{}</small></aside><div>{}<small>{} · {}</small><small>{}</small></div><b>{}</b></article>",
                    f(&it["id"]),
                    f(&it["mode"]),
                    f(&it["title"]),
                    f(&src["harness"]),
                    f(&src["repo"]),
                    f(&it["result"]),
                    html(label(it))
                )?;
            }
            out.push_str("</details>\n")
        }
        out.push_str("</section>\n");
        let snapshot = yaml(&self.repo, "harnesses.yaml")?;
        if let Some(s) = snapshot["snapshot"].as_str() {
            let date: NaiveDate = s.parse()?;
            writeln!(
                &mut out,
                "<section><h2>Сравнение проектов на {date}</h2><p>Значимость учитывает популярность, активность, цитирование в подборках и происхождение идей. Это исторический срез. Показатель не измеряет качество выпуска Arteliq.</p>"
            )?;
            let mut scores = array(&snapshot["harnesses"])
                .iter()
                .map(|h| (significance(h, date), h))
                .collect::<Vec<_>>();
            scores.sort_by(|a, b| {
                b.0["total"]
                    .as_f64()
                    .partial_cmp(&a.0["total"].as_f64())
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            for (score, h) in scores {
                writeln!(
                    &mut out,
                    "<article><b>{} / 100</b><div>{}<small>{}</small></div><aside>{}</aside></article>",
                    score["total"],
                    html(string(&h["repo"])),
                    html(string(&h["origin_note"])),
                    html(string(&h["metrics"]["license"]))
                )?;
            }
            out.push_str("</section>\n")
        }
        out.push_str("</html>\n");
        Ok(out)
    }
    pub fn render(&self, web: bool, check: bool) -> Result<PathBuf> {
        let (filename, output) = if web {
            ("docs/roadmap.html", self.html()?)
        } else {
            ("docs/ROADMAP.md", self.markdown()?)
        };
        let path = beneath(&self.repo, filename)?;
        if check {
            ensure!(
                fs::read_to_string(&path)?.replace("\r\n", "\n") == output,
                "{filename} is out of date"
            )
        } else {
            atomic(&path, output.as_bytes())?;
        }
        Ok(path)
    }
}
