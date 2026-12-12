# DroidHub Desktop

- Начальная версия линейки Desktop — `1.0.0`. Актуальная версия приложения хранится в `desktop/__init__.py`. В `pyproject.toml` указывается тот же номер для метаданных Python.
- Показывайте полную версию приложения мелким шрифтом внизу справа и в паспорте сборки. Версии встроенных сценариев ведутся независимо.
- Для следующей выпускаемой сборки с исправлениями увеличивайте последнюю цифру, например `1.0.1`. Если пользователь указывает номер, используйте его. Для выпуска ставьте тег `v<версия>` на точный коммит и сохраняйте прежние теги.
- Используйте GitHub только для хранения исходников и тегов. GitHub Actions отключён на уровне репозитория. Тесты, сборки и проверку выпусков запускайте на локальных машинах. Храните архивы сборок вне GitHub Actions. Не включайте Actions и не добавляйте workflows без прямого указания владельца.
- В конце ответа по каждой задаче Desktop обязательно указывайте актуальную версию отдельной строкой в формате «Актуальная версия — 1.0.0». Если установленная сборка и исходники разошлись, явно укажите обе версии.

## Автоматический выпуск DroidHub Desktop в T3

Для задач с выпуском этот протокол использует Linked Environments и нативный durable workflow `review-and-release` в T3 Code (без `LaunchAgent` и без файловой очереди `~/.local/state/agent-ready`). Один исполнитель на задачу. Публикация подписанного ZIP в GitHub Releases разрешена автоматически после проверок.

### VPS (разработка)

- Codex, OpenCode и Antigravity запускают `scripts/agent-flow.sh start <slug>` (или `~/.local/bin/agent-flow start <slug>`) в чистой рабочей папке. Команда создаёт ветку `auto/<slug>` от свежего `origin/main`. При доработке по замечаниям оставайся в существующей ветке `auto/<slug>`. Для параллельной задачи используй отдельную папку.
- До завершения проверь `git status`, `git diff` и новые файлы, убери посторонние файлы и секреты и прогони доступные проверки. По завершении задачи выполни `scripts/agent-flow.sh finish "описание изменения"`. Команда обновляет patch-версию в `desktop/__init__.py` и `pyproject.toml`, проверяет синтаксис и diff, сохраняет коммит и отправляет ветку `auto/<slug>` на GitHub. После передачи заморозь ветку до результата ревью.
- Делегируй приёмку на MacBook нативным workflow `review-and-release` (`t3_workflow` с `action: "start"` или `t3 workflow start review-and-release --key "droidhub-desktop-<slug>-<short-sha>" --input '<JSON>'`), передав `repo: "droidhub-desktop"`, `branch`, `sha`, `originalTask`, `acceptanceCriteria`, `changesSummary`, `checksSummary`, `knownLimitations`, `vpsThreadId` и `reviewerProvider` (`"codex"` по умолчанию).
- Если MacBook выключен или спит, durable workflow `review-and-release` сам переходит в ожидание внутри T3 Code и передаёт задачу при появлении MacBook онлайн. В конце ответа укажи ветку, SHA, изменения, пройденные проверки и `runId` workflow (статус проверяется через `t3 workflow show <runId>`).
- При поступлении в этот же тред возврата `[Автоматический возврат с MacBook]` (до 5 циклов) исправь замечания в той же ветке `auto/<slug>`, выполни `scripts/agent-flow.sh finish` и верни новый SHA через `t3_submit_output`, не запуская новый workflow. VPS-агент не мержит PR в `main` и не публикует релиз напрямую.

### MacBook (ревью, тест, сборка, авторелиз)

- Workflow `review-and-release` передаёт задачу независимому ревьюеру на MacBook (`reviewerProvider`, по умолчанию Codex). Локальная рабочая копия пользователя неприкосновенна — не модифицируй и не сбрасывай её.
- В отдельном временном клоне (`mktemp -d`) переключись на `origin/auto/<slug>`, проверь совпадение `HEAD` с переданным `FLOW_SHA` и проведи AI-ревью `git diff origin/main...HEAD`. Если найдены замечания — не сливай PR, удали временный каталог и верни `status: "changes_requested"` со списком `issues` через `t3_submit_output`.
- Если ревью пройдено, запусти `FLOW_REPO=droidhub-desktop FLOW_SHA=<SHA> python3 ~/.local/share/agent-flow/agent-release.py release auto/<slug>` (или `scripts/agent-flow.sh release auto/<slug>` с `FLOW_SHA`). Для выпуска нужны macOS arm64, `.venv` с `pytest` и `desktop/requirements-build.txt`, установленный DroidHub с Hub, сертификат подписи и авторизация GitHub через `git credential`.
- Сценарий в изолированной копии проверяет `SHA`, `pytest`, подписанную сборку и её паспорт, автоматически сливает PR, пересобирает пакет с SHA слияния, публикует тег `v<версия>` и ZIP с SHA-256 в GitHub Releases и удаляет только проверенную ветку. При сбое после слияния повтори `release` для того же `FLOW_SHA`. После завершения удали временный каталог и верни отчёт через `t3_submit_output`.
- Для переноса на другой проект замени адаптер `scripts/agent-release.py`, файлы версии и быстрые проверки в `scripts/agent-flow.sh`.
