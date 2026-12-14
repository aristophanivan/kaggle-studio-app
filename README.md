# Kaggle Studio

Нативное macOS-приложение и CLI (`kag`) на Rust для одновременной работы с несколькими аккаунтами (твинками) Kaggle и автоматизации запусков.

## Зачем это нужно

Когда тренируешь модели на нескольких аккаунтах Kaggle, быстро устаёшь от двух вещей: постоянно перелогиниваться в браузере, чтобы проверить квоты/ноутбуки, и бороться с официальным `kaggle` CLI, который плохо дружит с переключением аккаунтов и не умеет многих практичных вещей (шарить ноутбуки, останавливать раны по слагу, подбирать ускоритель соревнования, чистить за собой).

**Kaggle Studio** закрывает это одним набором:
- **Menu Bar Monitor** — компактный поповер в верхней панели macOS: показывает остаток GPU/TPU квот и активные кернелы с живыми таймерами по всем аккаунтам сразу.
- **Kaggle Studio (Desktop App)** — одно окно на WebKit, где у каждого аккаунта своё изолированное хранилище сессий и кук (`WKWebsiteDataStore` + локальный бекап кук, чтобы сессии не слетали). Переключение между твинками — в клик или `⌘1`–`⌘9`, порядок карточек меняется перетаскиванием.
- **`kag` CLI** — быстрая мультиаккаунтная обёртка над Kaggle API и фоновой автоматизацией приложения. Удобно использовать как руками из терминала, так и отдавать AI-агентам через готовый скилл.

## Основные возможности

- **Изолированные аккаунты без запросов к `Downloads`:** добавленные `kaggle.json` копируются в `~/.config/kaggle-bar/credentials/` (`0600`). Можно свободно удалять исходники и менять порядок аккаунтов перетаскиванием.
- **Темы без перезапуска:** `Kaggle Dark`, `Obsidian` и `Light` в Мониторе; `Kaggle Dark` и `Light` в Studio.
- **Ускорители соревнований (`RTX PRO 6000`, `H100`, `L4x4` и др.):** `kag` сам определяет доступный эксклюзивный ускоритель соревнования и запускает скрипт/ноутбук одной командой (`--accelerator auto`, с автоматическим отключением интернета там, где этого требует Kaggle).
- **Проброс второго competition-датасета через CPU-ноутбук:** Kaggle не даёт использовать ускоритель соревнования, если подключить два competition-датасета одновременно. При передаче `--data-competition <comp2>` `kag` сам поднимает (или переиспользует) приватный CPU-ноутбук, который копирует файлы `<comp2>` в `/kaggle/working`, и подключает его к основному GPU-ноутбуку как `kernel_sources`.
- **Автоудаление с сохранением артефактов:** `--auto-delete after-finish` или `--auto-delete 5m` дожидается финиша (или таймера), скачивает локально `status.json`, `logs.txt` и весь `output/`, после чего удаляет ноутбук на Kaggle через `DeleteKernel`.
- **Фоновый шаринг и остановка ноутбуков:** `kag kernels share` и `kag kernels stop` работают незаметно через фоновый headless WebKit в `Kaggle Studio --background` (окно не открывается, мышь не трогается).
- **Полный pass-through:** остальные команды официального Python `kaggle` CLI работают через `kag -a <acc> ...` с изолированными кредами нужного аккаунта.

## Структура проекта

```text
├── build.sh                     # Сборка release-бинарников, иконки и .app
├── install.sh                   # Установка в /Applications/Kaggle Studio.app и ~/.local/bin/kag
├── assets/                      # Info.plist и генератор AppIcon.icns
├── skills/kaggle-studio/        # Скилл для AI-агентов (Antigravity, Claude Code, Codex и др.)
└── crates/
    ├── kaggle-core/             # Конфиг, хранилище кредов, темы, асинхронный API-клиент
    ├── kaggle-studio-app/       # Нативное macOS-приложение (AppKit + WebKit + IPC-сокет)
    └── kag-cli/                 # CLI `kag` + фоновый воркер автоудаления
```

## Установка

Требуется macOS 14+, Xcode Command Line Tools (`swift`, `codesign`) и Rust (`cargo`). Для редких pass-through команд опционально нужен Python `kaggle` CLI (путь к интерпретатору можно задать через `KAG_PYTHON`).

```bash
git clone https://github.com/aristophanivan/kaggle-studio-app.git
cd kaggle-studio-app
./install.sh
```

Добавь `~/.local/bin` в `PATH`, импортируй `kaggle.json` и запусти монитор в фоне:

```bash
kag accounts add ~/Downloads/kaggle.json
kag status
open -g -a "/Applications/Kaggle Studio.app" --args --background
```

## Частые команды `kag`

```bash
# Квоты и запущенные кернелы по всем аккаунтам
kag status
kag status --json
kag running

# Найти эксклюзивный ускоритель соревнования
kag competitions accelerators generalist-gaming-agent

# Запустить скрипт на ускорителе comp1 с данными comp2 (через CPU data-bridge)
# и автоматически удалить ноутбук на Kaggle после выкачки логов и output
kag -a 1 kernels run train.py \
  --competition generalist-gaming-agent \
  --data-competition name-that-llm \
  --accelerator auto \
  --auto-delete after-finish \
  --save-dir ./runs/exp1

# Шаринг ноутбуков и датасетов на группу или между аккаунтами
kag kernels share owner/my-notebook --group my-team --role writer
kag datasets share owner/my-dataset --all-accounts --role reader

# Отмена любого кернела (включая QUEUED / ещё не стартовавшие) или массовая отмена
kag kernels cancel owner/my-notebook             # также работает kag kernels stop
kag -a 1 kernels cancel --all                    # отменить все активные и queued на аккаунте
kag kernels cancel --all-accounts                # отменить вообще все кернелы по всем аккаунтам
kag kernels cancel --queued --all-accounts       # отменить только стоящие в очереди (QUEUED)

# Удаление ноутбука (с сохранением логов и output)
kag kernels delete owner/my-notebook --save-dir ./saved_run

# Автосканирование паблик-кернелов и автосабмит (без участия агента)
# Ищет публичные ноутбуки лучше текущего скора аккаунта, копирует, ранит и сабмитит
kag -a 1 autosubmit -c name-that-llm --watch 30m
kag -a 1 autosubmit --all-entered --dry-run

# Переключение тем на лету
kag theme monitor obsidian
kag theme studio light
```

## Скилл для AI-агентов

Готовый скилл лежит в [`skills/kaggle-studio/SKILL.md`](skills/kaggle-studio/SKILL.md). После копирования агент сам проверяет свободные квоты по аккаунтам, запускает эксперименты через `kag`, шарит данные и забирает результаты:

```bash
mkdir -p ~/.gemini/config/skills/kaggle-studio
cp skills/kaggle-studio/SKILL.md ~/.gemini/config/skills/kaggle-studio/SKILL.md
```

## Лицензия

MIT — см. [LICENSE](LICENSE). Copyright (c) 2026 aristophanivan (Ivan Ternovskiy).
