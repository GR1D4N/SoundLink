# SoundLink

Плеер с библиотекой и плейлистами, синхронизированные комнаты и живые трансляции.
Источники: VK, YouTube, SoundCloud, Bandcamp, прямые ссылки, локальные файлы.

## Структура репозитория

```text
SoundLink/
├── MacOS/     # клиент для macOS (SwiftUI + AVFoundation)
├── Windows/   # клиент для Windows (Rust: egui, cpal, Symphonia)
└── Server/    # сервер комнат и трансляций (Go)
```

| Компонент | Документация |
|---|---|
| MacOS/ | [MacOS/README.md](MacOS/README.md) |
| Windows/ | [Windows/README.md](Windows/README.md) |
| Server/ | [Server/README.md](Server/README.md) — схема данных, REST/WS-контракт, деплой |

## Быстрый старт

```bash
# сервер (dev, без TLS)
cd Server && Scripts/run.sh                 # http://127.0.0.1:8090

# клиент macOS
cd MacOS && Scripts/run.sh

# клиент Windows
cd Windows && .\scripts\run.ps1             # release-сборка — scripts\build.ps1
```

В клиенте: раздел **ROOM'S** → `+` → название, адрес сервера
(`http://127.0.0.1:8090` для локального теста), источники, режим доступа.
Участники получают ссылку-приглашение `https://host/r/<комната>#<ключ>`; звук идёт
через прокси сервера, прямого доступа к источникам у клиентов нет.

## Деплой сервера

```bash
cd Server/deploy && ./deploy.sh soundlink.example.com
```

docker compose поднимает сервер и Caddy с автоматическим HTTPS (Let's Encrypt),
порты 80/443. Переменные и схема безопасности — в [Server/README.md](Server/README.md);
тестовый деплой на бесплатных платформах — в [docs/deploy-test-hosting.md](docs/deploy-test-hosting.md).
