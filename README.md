<p align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/brand/arteliq-logo-dark.svg"><img src="docs/brand/arteliq-logo.svg" alt="Arteliq" height="72"></picture></p>

**Arteliq** запускает команду ИИ-агентов на вашем компьютере. Вы задаёте цель, видите задачи и зависимости на доске, следите за проверками и забираете файлы результата. Если работа остановилась, по журналу можно понять причину и продолжить с сохранённой доски.

[Скачать 0.2.0](https://github.com/MisterReds/arteliq/releases/tag/v0.2.0) · [Что изменилось](docs/0.2.0-release.md) · [Руководство](docs/GUIDE.md) · [Как устроена проверка](docs/ARCHITECTURE.md) · [Сообщить об ошибке](https://github.com/MisterReds/arteliq/issues)

<p align="center"><img src="docs/img/app-project-light.png" alt="Готовый проект с тремя проверенными задачами, двумя воркерами и заключением аудитора" width="960"></p>

В версии 0.2.0 команда `arteliq`, планировщик, воркеры, проверяющие, сервер панели и установка написаны на Rust. Интерфейс компилируется из Rust в WebAssembly и встроен в исполняемый файл. Для запуска не нужны Python, Node.js, Cargo или отдельная база данных. Для просмотра панели нужен браузер. К реальным моделям Arteliq подключается через Codex CLI, Claude Code или API.

## Установка

Скачайте [готовую программу и контрольную сумму](https://github.com/MisterReds/arteliq/releases/tag/v0.2.0) для своей системы. Можно запускать файл сразу или воспользоваться загрузчиком. Загрузчик сверяет SHA-256 и вызывает встроенную команду `install` от имени текущего пользователя.

| Система | Архитектура | Куда устанавливаются команды по умолчанию |
|---|---|---|
| Linux с glibc 2.34 или новее | x86-64, ARM64 | `~/.local/bin` |
| macOS 13 и новее | Apple Silicon, Intel | `~/.local/bin` |
| Windows | x86-64 | `%USERPROFILE%\.artel\bin` |

**Linux и macOS**

```bash
curl -fLsS https://raw.githubusercontent.com/MisterReds/arteliq/v0.2.0/install.sh -o install.sh
bash install.sh --port 8790 --shortcut
"$HOME/.local/bin/arteliq" app --port 8790
```

**Windows PowerShell**

```powershell
Invoke-WebRequest https://raw.githubusercontent.com/MisterReds/arteliq/v0.2.0/install.ps1 -OutFile install.ps1
.\install.ps1 -Port 8790 -Shortcut
& "$env:USERPROFILE\.artel\bin\arteliq.exe" app --port 8790
```

Добавьте каталог установки в `PATH` для короткой команды `arteliq`. Команда `artel` запускает ту же программу. Если приложение уже установлено через другой менеджер пакетов или прежний установщик, сначала прочитайте [инструкцию по переходу](docs/GUIDE.md#переход-с-предыдущей-версии).

[PyPI](https://pypi.org/project/arteliq/0.2.0/) остаётся дополнительным способом установки. Команда `pip install arteliq==0.2.0` в подходящем окружении устанавливает нативные команды. Импортируемого модуля `artel` больше нет. При обновлении используйте тот же способ установки.

## Первый проект без подписки

```bash
arteliq --version
arteliq run "Подготовить отчёт о проверке сборки" --name report --provider scripted --runtime native
arteliq status report
arteliq metrics report --json
arteliq app --port 8790
```

Откройте проект на [локальной панели](http://127.0.0.1:8790/). Перейдите на вкладку «Доска», выберите карточку и посмотрите её проверки. Во вкладке «Файлы» откройте `report.md`. В успешно завершённом примере там есть `VERIFIED`.

`scripted` выполняет фиксированный сценарий из трёх задач с локальными командами проверки. Для него нужны POSIX-оболочка и утилиты `test`, `ls`, `grep`. На Windows подойдёт Git for Windows с Bash. Снимки экрана сделаны на таких прогонах. Расход токенов в сценарии синтетический.

<p align="center"><img src="docs/img/app-portfolio-dark.png" width="610" alt="Три завершённых демонстрационных проекта в тёмной теме"> <img src="docs/img/phone-project-light.png" width="178" alt="Обзор проекта на узком экране"></p>

## Работа со своим кодом

1. Выполните `arteliq providers` или откройте «Подключения». Выберите клиента и проверьте вход в аккаунт. Вызовы модели могут расходовать лимиты подписки или API.
2. Подготовьте чистую копию проекта. `--seed` копирует исходные файлы в каталог нового проекта. **`--workdir` меняет указанный каталог на месте.** Перед работой сохраните изменения в Git.
3. Назовите ожидаемое поведение и способ проверки. В этом примере Codex работает с копией Rust-проекта, где уже есть тесты округления.

```bash
arteliq run "Исправь округление половин от нуля в src/amounts.rs. Проверь cargo test --locked." \
  --name rounding --seed ./my-crate --runtime codex --parallel 2 --worktrees
arteliq log rounding
arteliq metrics rounding --json
```

Планировщик разбивает цель на карточки. Воркер получает свою карточку, критерии и доступные инструменты. Менеджер запускает проверки, отправляет работу на ревью и при необходимости возвращает её на исправление. С `--worktrees` менеджер сверяет принятую ревизию перед интеграцией. Для этого нужен Git.

Для небольшого проекта без повторных попыток отдельный итоговый аудит может быть пропущен. Чтобы требовать аудит, задайте `roles.skip_on_easy: false`. [Короткий маршрут для локальной правки](docs/0.2.0-adaptive.md) включается отдельно флагом `--adaptive`.

## Контроль и безопасность

- `arteliq status` показывает список проектов. `arteliq resume ИМЯ` продолжает работу. `arteliq why --project ИМЯ --no-model` объясняет сбой по локальным данным.
- Доска, журнал и настройки хранятся в `~/.artel`. Для отдельного профиля задайте `--home ПУТЬ` или `ARTEL_HOME`. Секреты передавайте через окружение и штатный вход в клиент.
- Агенты могут запускать команды. Проверьте режим изоляции в панели. В режиме `auto` при отсутствии доступной песочницы команды могут выполняться с правами вашего пользователя. Для обязательной изоляции команд Arteliq укажите конкретный механизм и `require: true`. [Границы защиты](docs/GUIDE.md#изоляция-и-доверие).
- Сервер по умолчанию доступен только на этом компьютере. Для [доступа с телефона](docs/REMOTE.md) включите авторизацию и используйте HTTPS.

## Сборка и проверка

Нужны Rust с Cargo, цель WebAssembly и системные инструменты сборки C для встроенных библиотек. В CI используется Rust 1.101.0. Сборка сама компилирует браузерную часть и встраивает её в программу.

```bash
rustup target add wasm32-unknown-unknown
cargo build --locked --release --bin arteliq
cargo run --locked --example gates -- --quick
cargo test --locked --all-targets
cargo test --locked --manifest-path browser/Cargo.toml
cargo test --locked --test dashboard browser_workflow -- --ignored
cargo run --locked --example startup -- target/release/arteliq 15
```

Тест в Chrome работает на Unix и использует временный профиль. В Linux с glibc и Bubblewrap можно [проверить автономный запуск](docs/SPEC.md#проверка-из-исходников) в пустой файловой системе. Замер запуска проверяет готовность HTTP-сервера и повторное открытие с пустым `PATH`. Время отрисовки окна браузера в этот замер не входит.

[Спецификация](docs/SPEC.md) · [Проверка изменений и расхода](docs/0.2.0-P0.md) · [План](docs/ROADMAP.md) · [История исследований](docs/HARNESS_REGISTRY.md) · [Лицензия Apache-2.0](LICENSE)
