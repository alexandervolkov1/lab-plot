# Steel Language Server для lab-plot

[`steel-lsp/globals.scm`](../steel-lsp/globals.scm) перечисляет функции,
которые lab-plot добавляет в Steel Engine из Rust и Scheme. Для каждого
имени файл вызывает `#%register-global` с одной строкой. LSP учитывает имя
при диагностике и автодополнении. Определения и сигнатуры функций находятся
в приложении. [Справочник Steel API](steel-api.md)

## Zed под Windows

Откройте корень `lab-plot` как папку проекта. Если Zed запрашивает доверие
к рабочему дереву, проверьте настройки проекта и подтвердите доверие для
этой папки. Расширение **Scheme** должно находить установленный сервер в
`PATH`. Из PowerShell расположение можно проверить командой
`Get-Command steel-language-server`. [Доверие к рабочим деревьям в Zed](https://zed.dev/docs/worktree-trust)

Проектный [`.zed/settings.json`](../.zed/settings.json) задаёт
`lsp.steel-language-server.binary.env.STEEL_LSP_HOME` как `./steel-lsp`.
Проверено с Zed 1.30.2, расширением Scheme 0.0.6 и Steel Language Server
0.8.3. Zed передаёт переменную процессу LSP и запускает его из корня
рабочего дерева. Относительный путь разрешается от этого каталога.
Глобальные настройки Zed для подключения не нужны.
[Настройки языковых серверов Zed](https://zed.dev/docs/configuring-languages)

После изменения `globals.scm` откройте файл Scheme и выполните
**editor: restart language server** из палитры команд. Открытие только
отдельного файла или папки `scripts` может создать рабочее дерево без
проектных настроек из корня. [Перезапуск языкового сервера в Zed](https://zed.dev/docs/troubleshooting#language-server-issues)

## Переменная STEEL_LSP_HOME

Переменная задаёт каталог конфигурации, а сам сервер выполняет обычные
файлы верхнего уровня этого каталога при запуске. Имя `globals.scm`
служит соглашением. В Steel Language Server 0.8.3 без переменной
используется `$STEEL_HOME/lsp`, по умолчанию `%USERPROFILE%\.steel\lsp`
в Windows. При заданном `STEEL_LSP_HOME` сервер читает только указанный
каталог. Проектная настройка Zed действует для процесса LSP своего
рабочего дерева.
[Загрузка конфигурации в Steel](https://github.com/mattwparas/steel/blob/498eacfc41b21d52ea81b3fd4c7722acffe423c8/crates/steel-language-server/src/backend.rs)

В другом редакторе задайте переменную для процесса LSP конкретного
проекта. Абсолютный путь можно вычислить из корня репозитория в PowerShell.
Затем запустите клиент LSP из того же сеанса или передайте вычисленный
путь через его проектную конфигурацию.

```powershell
$env:STEEL_LSP_HOME = (Resolve-Path .\steel-lsp).Path
```

## Проверенные возможности

| Возможность | Результат с Steel Language Server 0.8.3 |
| --- | --- |
| Диагностика | Зарегистрированные функции больше не считаются свободными идентификаторами. Незарегистрированное `nonexistent-function` по-прежнему диагностируется. |
| Completion | Возвращает имя для вставки. Регистрация не добавляет список параметров или документацию к записи автодополнения. |
| Hover | Для внешних имён, объявленных через `#%register-global`, сервер возвращает `null`. |
| Signature help | Сервер не объявляет `signatureHelpProvider`. Прямой запрос возвращает `-32601 Method not found`. |

Через JSON-RPC проверены `initialize`, `textDocument/didOpen` и ответы
для `scripts/arduino-start.scm`, `scripts/arduino-pid-control.scm`,
`scripts/live-indicators-demo.scm` и `scripts/scenario-thermal-demo.scm`.
Для этих файлов сервер вернул пустые списки диагностик. В контрольном файле
вызовы `lab/status`, `plot/add!`, `ui/show!` и `scenario/status`
распознаны, единственная диагностика относится к `nonexistent-function`.

## Добавление функции

При добавлении или удалении публичной функции синхронизируйте
`globals.scm` и [справочник Steel API](steel-api.md). Сохраняйте по
одному вызову `#%register-global` на строку. Внутренние имена сценарного
планировщика остаются в реализации.

```powershell
$env:RUST_TEST_THREADS = '2'
cargo test --locked --bin lab-plot steel_lsp_globals_match_the_application_engine
```

Тест получает видимые имена через `Engine::readable_globals` до и после
штатных регистраций приложения. Он сравнивает разность со списком LSP и
проверяет дубликаты. Так обнаруживаются пропуски и устаревшие имена, в том
числе после изменений регистраций через циклы и вспомогательные функции.
