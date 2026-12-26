[← MeowLights](../README.ru.md) · [English](server.md)

# Connected Mode: приватная библиотека и плеер

MCP остаётся **там, где агент запускает инструменты**. Тот же процесс stdio по профилю подключается к серверу через HTTPS по LAN или VPN. Провайдеру модели не нужен доступ в домашнюю сеть. Если с машины агента нет маршрута, передай файл `.meow.json`. Не нужен ни облачный посредник, ни входящий порт на машине агента.

**Проба на одной машине.** Из закрытой папки с распакованным комплектом выполни команды ниже. В репозитории замени `./meowlights` на `./target/release/meowlights`. По умолчанию сервер доступен только на `127.0.0.1:7491`. Для двух машин добавь при инициализации `--listen PRIVATE_IPV4:7491` с постоянным адресом LAN или VPN. Разреши доступ только доверенным узлам через файрвол. Не пробрасывай порт в интернет и не подключай публичный прокси.

```sh
./meowlights server init --state .meowlights-server
./meowlights server invite --state .meowlights-server --role author -o editor.meow-invite
./meowlights server run --state .meowlights-server --allow examples/winter.meow.json
```

**На машине агента** открой второй терминал. Передай приглашение по защищённому каналу: в нём одноразовый секрет и сертификат сервера. На подключение есть десять минут. Сохрани ID из ответа `invite`. В конфигурации MCP замени [локальную запись](agents.ru.md) на JSON ниже, подставив абсолютные пути. Каждому агенту выдай отдельный профиль и рабочую папку.

```sh
./meowlights pair editor.meow-invite --profile home.meow-profile
./meowlights remote --profile home.meow-profile status
./meowlights remote --profile home.meow-profile push examples/winter.meow.json
./meowlights remote --profile home.meow-profile list
```

```json
{"command":"/absolute/path/to/meowlights","args":["mcp","--workspace","/private/work","--profile","/private/home.meow-profile"]}
```

- `reader` (по умолчанию) добавляет `player_status`, `list_projects` и `pull_project`. Клиент получает координаты, но не профиль контроллера. Превью строится локально. После изменений на сервере переподключи MCP.
- `author` добавляет `push_project`. Публикация открывает **все исходники проекта** всем читателям в виде неизменяемой ревизии. Сервер не исполняет, не одобряет, не устанавливает и не запускает загруженный проект. Попробуй: *Забери ревизию из списка, добавь тёплый янтарный финал, покажи MP4 и дождись разрешения на публикацию.*
- `operator` дополнительно получает `play_project` и `stop_player`. При старте сервер заранее рендерит только проверенные локальные файлы `--allow FILE` (флаг можно повторять, до 32 циклов и 128 МиБ суммарно). Одобрение открывает метаданные, но не исходники. Чтобы одобрить новую работу, скачай её через `remote --profile PROFILE pull REV -o NEW_FILE`, проверь офлайн и перезапусти сервер с проверенным файлом. Автозапуска нет.

**Показ:** в `status` проверь `live`, `approved`, `instance` и карту. Только на свободном плеере выполни `remote --profile PROFILE play REV --instance INSTANCE`. Ответ `starting` не означает успех: дождись `playing` и роста `frames`. После отключения клиента цикл продолжится. Для остановки выполни `remote --profile PROFILE stop SESSION` и проверь `idle`. При перезапуске меняется `instance`. Без явных `--map MAP --device PIN` в дополнение к `--allow` сервер только симулирует показ. Один плеер управляет одной гирляндой; [ограничения транспорта](playback.ru.md). При Ctrl+C плеер пытается восстановить прежний режим. При ошибке проверь контроллер.

**Приватность:** не клади состояние сервера, приглашения и профили в Git, чат или общие папки. Закрой доступ средствами ОС (в Windows настрой ACL). Профиль даёт доступ до отзыва. На сервере `server revoke --state .meowlights-server GRANT_ID` отзывает приглашение или профиль и останавливает запущенный им сеанс. Скачанные копии останутся у клиентов. Если подключение оборвалось после обмена секрета, отзови доступ и выпусти новое приглашение.

## Docker · Linux x86_64

В серверном образе есть «Зима», но нет FFmpeg и компилятора. Запускай на Linux от обычного пользователя. Сеть хоста нужна для привязки к конкретному адресу из сертификата. Здесь сервер доступен **только на 127.0.0.1:7491**. Не пробрасывай порт. При повторном запуске пропусти `init`. Если нет доступа к реестру, загрузи образ `docker-linux-x86_64.tar.gz` из релиза через `docker load -i ФАЙЛ` и подставь `image=meowlights:ci`.

```sh
image=ghcr.io/khmm12/meowlights:0.6.0
mkdir -m 700 lights-data
run_lights() {
  docker run --rm --network host --read-only --cap-drop ALL \
    --user "$(id -u):$(id -g)" -v "$PWD/lights-data:/data" "$image" "$@"
}
run_lights server init --state /data/state
run_lights server run --state /data/state --allow examples/winter.meow.json
```

В соседнем терминале выполни `./meowlights server health --state lights-data/state` из комплекта для своей ОС. Команда проверяет HTTPS с закреплённым сертификатом, а не доступность гирлянды. Используй тот же путь к состоянию для приглашений. Держи папку вне Git и закрой доступ посторонним.

## Prometheus

По умолчанию оба способа экспорта отключены. Для `server run` флаг `--metrics-peer IP` включает HTTPS `GET /metrics` для одного конкретного приватного IPv4-адреса источника. Это фильтр по адресу, **не авторизация по токену**. Не указывай общий NAT или прокси. Возьми сертификат из `endpoint.json` (поле `certificate`, DER в base64), преобразуй в PEM и укажи в `tls_config.ca_file`. Не отключай проверку TLS.

Альтернатива — `--metrics-dir DIR`: раз в десять секунд атомарно заменяет `DIR/meowlights.prom`. Выдели отдельную папку с правом записи для сборщика текстовых файлов node_exporter. После остановки файл остаётся: проверяй возраст `time() - meowlights_snapshot_timestamp_seconds`. `meowlights_live` означает, что устройство задано в настройках, а не что подключение установлено. `rate(meowlights_frames_total[2m])` считает завершённые вызовы вывода, включая симуляцию, а не доставку UDP. Во время показа сравнивай с `meowlights_target_fps`. Пропуски и ошибки — `meowlights_skipped_frames_total` и `meowlights_playback_failures_total`. При перезапуске счётчики обнуляются.
