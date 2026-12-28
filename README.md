# SoundLink

Экосистема SoundLink: потоковое прослушивание музыки из разных источников (VK, YouTube, SoundCloud, Bandcamp, прямые ссылки, локальные файлы) с синхронизацией состояния между участниками комнаты.

## Структура репозитория

```text
SoundLink/
├── MacOS/     # Нативный клиент для macOS (SwiftUI + AVFoundation)
├── Windows/   # Нативный клиент для Windows (Rust: egui, cpal)
└── Server/    # Сервер комнат (Go): REST + WebSocket, парсинг ссылок, проксирование аудио
```

| Компонент | Стек | Документация |
|---|---|---|
| **MacOS/** | Swift 6, SwiftUI, AVFoundation | [MacOS/README.md](MacOS/README.md) |
| **Server/** | Go 1.27+, gorilla/websocket, yt-dlp | [Server/README.md](Server/README.md) — контракт REST/WS и деплой |
| **Windows/** | Rust, egui/eframe, cpal, Symphonia | [Windows/README.md](Windows/README.md) |

## Быстрый старт

```bash
# 1. Сервер (dev, без TLS)
cd Server && Scripts/run.sh                 # http://127.0.0.1:8090

# 2. Клиент (macOS)
cd MacOS && Scripts/run.sh                  # сборка и запуск SoundLink.app

# 2. Клиент (Windows, Rust/egui)
cd Windows && .\scripts\run.ps1             # из исходников; release — scripts\build.ps1
```

В клиенте: раздел **ROOM'S** в сайдбаре → «+» → название комнаты, адрес сервера
(`http://127.0.0.1:8090` для локального теста), источники и режим доступа. После
создания клиент получает ссылку-приглашение `https://host/r/<комната>#<ключ>` —
получившие её слушают синхронизированный аудиопоток без прямого доступа к источникам.

## Деплой сервера

Одна команда (docker compose поднимает сервер и Caddy с автоматическим
HTTPS/Let's Encrypt, занимает порты 80/443):

```bash
cd Server/deploy && ./deploy.sh soundlink.example.com
```

Подробности, переменные окружения и схема безопасности — в [Server/README.md](Server/README.md).
Быстрый тестовый деплой на бесплатных платформах (Fly.io, туннель, Northflank) —
в [docs/deploy-test-hosting.md](docs/deploy-test-hosting.md).
