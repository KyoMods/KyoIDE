# ARCHITECTURE.md — KyoIDE (Native Rust + GPUI Cross-Platform iOS IDE)

> **Статус документа:** Нормативная спецификация (Single Source of Truth) для поэтапной генерации кода моделью **DeepSeek-V4.1-Flash-1214**.  
> **Целевые платформы хоста:** Linux (x86_64, Wayland/X11, KVM) и Windows 11 (x86_64, WSL2 + Nested Virtualization `/dev/kvm`, нативный USB/Wi-Fi доступ к iOS через Apple Mobile Device Service).  
> **Версия архитектуры:** 1.0.0  
> **Ограничения продукта:**
> - **Один нативный бинарник** `kyo-ide` (`~30–50 МБ` release, stripped, thin-LTO).
> - **Потребление RAM в простое:** `~60–100 МБ` (без запущенной QEMU VM).
> - **Бюджет кадра UI:** `8.33 мс` (120 FPS на GPU через `gpui`).
> - **Запрещено в рантайме:** Electron, WebView-оболочки, JVM, Python (`pymobiledevice3`), Node.js, `usbipd`.
> - **Внешние системные зависимости:** `usbmuxd` (Linux) / Apple Mobile Device Service (Windows), `zsign`/`zsign.exe`, опционально `xtool`, `Theos`, `Bazel`, `sourcekit-lsp`, `wsl.exe` (Windows), `qemu-system-x86_64` (профиль VM).

---

## Оглавление

1. [Инварианты системы и словарь новых типов](#1-инварианты-системы-и-словарь-новых-типов)
2. [Полное дерево директорий и файлов проекта](#2-полное-дерево-директорий-и-файлов-проекта)
3. [`Cargo.toml` манифест](#3-cargotoml-манифест)
4. [Архитектура GPUI, State Management и мост Tokio <-> GPUI](#4-архитектура-gpui-state-management-и-мост-tokio---gpui)
5. [Архитектура кастомного редактора кода (Rope + Tree-sitter + Logos + LSP)](#5-архитектура-кастомного-редактора-кода-rope--tree-sitter--logos--lsp)
6. [Точные контракты модулей (Трейты, структуры, сигнатуры)](#6-точные-контракты-модулей-трейты-структуры-сигнатуры)
   - 6.1. [Ошибки и общие типы (`src/error.rs`, `src/types.rs`)](#61-ошибки-и-общие-типы-srcerrorrs-srctypesrs)
   - 6.2. [Платформа и гибридное окружение (`src/platform/`)](#62-платформа-и-гибридное-окружение-srcplatform)
   - 6.3. [Оркестратор сборок и 4 профиля (`src/build/`)](#63-оркестратор-сборок-и-4-профиля-srcbuild)
   - 6.4. [Контроллер headless VM: QEMU + KVM + Anathema (`src/vm/`)](#64-контроллер-headless-vm-qemu--kvm--anathema-srcvm)
   - 6.5. [Подпись, патчинг и инжект твиков (`src/signing/`)](#65-подпись-патчинг-и-инжект-твиков-srcsigning)
   - 6.6. [Нативный iOS-слой без Python (`src/device/`)](#66-нативный-ios-слой-без-python-srcdevice)
   - 6.7. [LSP-клиент для `sourcekit-lsp` (`src/lsp/`)](#67-lsp-клиент-для-sourcekit-lsp-srclsp)
   - 6.8. [Конфигурация и безопасное хранилище (`src/config/`)](#68-конфигурация-и-безопасное-хранилище-srcconfig)
7. [Пошаговые Data Flow пайплайны (End-to-End)](#7-пошаговые-data-flow-пайплайны-end-to-end)
   - 7.1. [Сценарий 1: Run (Build -> Sign -> Deploy -> Logs)](#71-сценарий-1-run-build---sign---deploy---logs)
   - 7.2. [Сценарий 2: Первый запуск на Windows (WSL2 + `.wslconfig` + USB)](#72-сценарий-2-первый-запуск-на-windows-wsl2--wslconfig--usb)
   - 7.3. [Сценарий 3: Редактирование `.swift` / `Tweak.x` -> Rope -> Tree-sitter -> LSP -> GPUI](#73-сценарий-3-редактирование-swift--tweakx---rope---tree-sitter---lsp---gpui)
8. [Обработка ошибок, отмена задач, процесс-деревья и безопасность](#8-обработка-ошибок-отмена-задач-процесс-деревья-и-безопасность)
9. [Дорожная карта реализации (Phases 1–5)](#9-дорожная-карта-реализации-phases-15)
10. [Жёсткие правила генерации кода для DeepSeek-V4.1-Flash-1214](#10-жёсткие-правила-генерации-кода-для-deepseek-v41-flash-1214)

---

## 1. Инварианты системы и словарь новых типов

Эти правила **нельзя нарушать** ни в одной фазе разработки:

1. **Единственный владелец UI-состояния:** Всё состояние UI и документов в памяти живёт исключительно в главном потоке GPUI внутри `Entity<T>`. Использование `Arc<Mutex<...>>` или `Arc<RwLock<...>>` для хранения UI-состояния **запрещено**.
2. **Неблокирующий UI-поток:** Любой файловый ввод-вывод (кроме явного мелкого старта конфига до открытия окна), запуск процессов, SSH, QMP, `idevice`, `zsign`, парсинг больших `.ipa` выполняются **только** в `TokioBridge` (фоновый пул потоков Tokio).
3. **Разделение доменов путей (Windows vs WSL2 vs macOS VM):** Для предотвращения передачи `C:\...` в `wsl.exe` или `/mnt/c/...` в `zsign.exe` используются строгие newtype-обёртки:
   - `HostPath(PathBuf)` — путь на ОС хоста (Linux `/` или Windows `C:\...`). Всегда используется в `FileTree`, `Editor`, `zsign`, `idevice`, `Keyring`.
   - `EnvPath(String)` — POSIX-путь внутри `BuildEnvironment` (на Linux совпадает с `HostPath`, на Windows — `/mnt/c/...` или путь внутри WSL2).
   - `VmPath(String)` — POSIX-путь внутри гостевой macOS 27 VM (например, `/Volumes/KyoWorkspace/MyApp`).
4. **Windows USB-инвариант:** На Windows крейт `idevice` и `zsign.exe` **всегда** запускаются нативно на хосте Windows. Они подключаются к Apple Mobile Device Service (`127.0.0.1:27015`). Внутрь WSL2 пробрасываются только тулчейны сборки (`xtool`, `Theos`, `Bazel`, `sourcekit-lsp`, `qemu-system-x86_64`).
5. **Батчинг высокочастотных потоков:** `syslog_relay` и stdout/stderr компиляторов никогда не вызывают `cx.notify()` на каждую строку. События проходят через `EventCoalescer` и сливаются в кольцевой буфер `LogRingBuffer` пачками каждые `16 мс` (при активной прокрутке) / `33 мс` (по умолчанию), максимум `512` записей за тик.
6. **Виртуализация списков:** Редактор кода, файловое дерево, консоль сборки и `syslog` рисуют **только видимый диапазон строк** (`visible_range`, сложность кадра `O(viewport_height / line_height)`).
7. **Никаких секретов в открытом виде:** Пароль `.p12` существует только как `zeroize::Zeroizing<String>` и хранится в системном Keyring / Windows Credential Manager. Запрещено логировать его или возвращать в `Debug`-форматировании.
8. **Проверка актуальных ревизий перед компиляцией:** В каталоге `reference/` пользователь хранит:
   - `reference/zed_Cargo.toml` — для фиксации точного `rev` крейтов `gpui` / `gpui_platform`.
   - `reference/idevice_README.md` — для сверки точных имён Cargo-фич крейта `jkcoxson/idevice`.
   - `reference/zsign_help.txt` — для сверки флагов локальной сборки `zsign`.
   - `reference/xtool_help.txt` — для сверки субкоманд локальной сборки `xtool`.
   - `reference/anathema_notes.md` — параметры запуска `qemu-system-x86_64` / `anthem-qemu`, UEFI `anathema-xboot`, поддержка `virtiofs` vs `9p`.
9. **Виртуальная машина и экосистема Anathema/Stambha:**
   - Основной поддерживаемый VM-бэкенд — **Anathema** (запуск x86_64-ядра macOS 27 из KDK с UEFI-загрузчиком `anathema-xboot`, userspace на базе Rosetta cryptex + AOT-рекомпилированных бинарников `m27aot` в `QEMU + /dev/kvm` без GPU passthrough).
   - Поскольку гостевое x86_64-ядро macOS 27 не гарантирует наличие kext для `virtiofs`, транспорт общей папки проектируется через стратегию `SharedDirTransport` (`VirtioFs`, `Plan9`, `SftpTarSync`). **Fallback по умолчанию — `SftpTarSync` по SSH (`russh`)**, если `virtiofs`/`9p` недоступен.
   - Поле `VmBackendKind::StambhaArm64e` заложено как расширяемая заглушка для будущей поддержки нативного `arm64e` рантайма (`Stambha`).

---

## 2. Полное дерево директорий и файлов проекта

```text
KyoIDE/
├── Cargo.toml
├── Cargo.lock                        # Фиксируется после Фазы 1
├── ARCHITECTURE.md                   # Этот документ
├── build.rs                          # Встраивание queries/, иконки (Win32 resource)
├── reference/                        # Внешние эталоны (не компилируются)
│   ├── zed_Cargo.toml
│   ├── idevice_README.md
│   ├── zsign_help.txt
│   ├── xtool_help.txt
│   └── anathema_notes.md
├── assets/
│   ├── icons/                        # Минималистичные SVG-иконки (файлы, toolbar, статусы)
│   └── fonts/                        # Опционально встроенный моноширинный шрифт (или системный)
├── queries/                          # Tree-sitter queries (встраиваются через include_str!)
│   ├── swift/highlights.scm
│   ├── objc/highlights.scm
│   ├── c/highlights.scm
│   ├── cpp/highlights.scm
│   ├── starlark/highlights.scm
│   ├── json/highlights.scm
│   ├── toml/highlights.scm
│   └── bash/highlights.scm
├── scripts/
│   └── wsl-exec-wrapper.sh           # POSIX-обёртка для трекинга PGID и отмены внутри WSL2
└── src/
    ├── main.rs                       # Точка входа: panic hook, tracing, Application::new().run()
    ├── lib.rs                        # Реэкспорт модулей для unit/integration тестов
    ├── error.rs                      # KyoError, DomainError enums, ErrorCode, user_hint()
    ├── types.rs                      # Newtypes: HostPath, EnvPath, VmPath, DeviceId, CertId, BuildProfile
    │
    ├── app/                          # Ядро GPUI-приложения и жизненный цикл
    │   ├── mod.rs
    │   ├── tokio_bridge.rs           # GlobalTokio (аналог gpui_tokio): spawn, spawn_blocking, abort on drop
    │   ├── app_state.rs              # Глобальный AppState (конфиг, реестры, ссылки на сервисы)
    │   ├── actions.rs                # gpui::actions! (Run, Build, Stop, OpenFile, TogglePanel, ...)
    │   ├── keymap.rs                 # Базовые keybindings (Linux/Windows Ctrl-схема)
    │   └── theme.rs                  # Палитра цветов, метрики шрифтов, синтаксические цвета
    │
    ├── runtime/                      # Примитивы многопоточного стриминга и отмены
    │   ├── mod.rs
    │   ├── cancellation.rs           # CancellationRegistry (app -> workspace -> task hierarchy)
    │   ├── log_buffer.rs             # LogRingBuffer (VecDeque, cap 50_000, фильтрация/поиск)
    │   └── coalescer.rs              # EventCoalescer (16ms/33ms батчинг flume -> Entity)
    │
    ├── config/                       # Конфигурация и безопасное хранение секретов
    │   ├── mod.rs
    │   ├── models.rs                 # AppConfig, ProjectConfig, CertMetadata, VmProfileConfig
    │   ├── store.rs                  # Atomic JSON/TOML ConfigStore (temp + fsync + rename)
    │   └── secrets.rs                # SecretStore trait + KeyringSecretStore (zeroize)
    │
    ├── platform/                     # Абстракция ОС хоста и WSL2
    │   ├── mod.rs
    │   ├── path_translator.rs        # PathTranslator trait + IdentityTranslator + WslPathTranslator
    │   ├── environment.rs            # BuildEnvironment trait, CommandSpec, OutputLine, ProcessHandle
    │   ├── unix_env.rs               # HostUnixEnvironment (/bin/sh, setsid, killpg, /dev/kvm)
    │   ├── windows_wsl_env.rs        # WindowsWslEnvironment (wsl.exe, CREATE_NO_WINDOW, Job Object)
    │   ├── process_supervisor.rs     # Кроссплатформенный kill process tree (PGID / JobObject)
    │   └── wsl_bootstrap.rs          # WslHealthReport, парсинг/патчинг .wslconfig, wsl --import
    │
    ├── project/                      # Детект проекта, дерево файлов, file watcher
    │   ├── mod.rs
    │   ├── detector.rs               # ProjectDetector (xtool.yml, Makefile+control, .xcodeproj, MODULE.bazel)
    │   ├── manifest.rs               # ProjectManifest (имя, Bundle ID, targets, build profile)
    │   ├── file_tree.rs              # Виртуализируемый плоский индекс дерева файлов (ignore rules)
    │   └── watcher.rs                # FileWatcher на notify-debouncer-mini -> flume
    │
    ├── editor/                       # Кастомный движок редактора кода на GPUI
    │   ├── mod.rs
    │   ├── buffer.rs                 # RopeBuffer (ropey::Rope, line endings, version counter)
    │   ├── selection.rs              # Cursor, Selection, CursorSet (multi-cursor, affinity)
    │   ├── history.rs                # UndoStack с группировкой правок по времени/типу
    │   ├── syntax.rs                 # SyntaxEngine (tree-sitter incremental parse + HighlightSpan)
    │   ├── logos.rs                  # LogosScanner (overlay токены %hook..%end) + LogosSourceMap
    │   ├── lsp_sync.rs               # PositionMapper (UTF-16 <-> char <-> byte), debounce didChange
    │   ├── state.rs                  # DocumentState (Entity<DocumentState>) + open docs cache
    │   ├── input_handler.rs          # EntityInputHandler (IME, Unicode/Cyrillic, marked text)
    │   └── view.rs                   # EditorView (виртуализированный Canvas/line renderer, gutter, overlays)
    │
    ├── lsp/                          # Встроенный LSP-клиент (sourcekit-lsp)
    │   ├── mod.rs
    │   ├── transport.rs              # JSON-RPC 2.0 framing (Content-Length header, stdin/stdout)
    │   ├── client.rs                 # LspClient trait + SourceKitLspClient
    │   ├── diagnostics.rs            # DiagnosticStore (по HostPath, severity sort, Logos filter)
    │   └── coordinator.rs            # LspCoordinator (перезапуск с backoff, трансляция URI)
    │
    ├── build/                        # Оркестратор сборок и 4 бэкенда
    │   ├── mod.rs
    │   ├── backend.rs                # BuildBackend trait, BuildRequest, BuildEvent, BuildArtifact
    │   ├── orchestrator.rs           # BuildOrchestrator (state machine: Build->Sign->Deploy->Launch)
    │   ├── diagnostic_parser.rs      # Парсер ошибок Swift/Clang/Make/xcodebuild/Bazel в Diagnostics
    │   ├── xtool_backend.rs          # XtoolBackend (xtool dev build --ipa, парсинг xtool.yml)
    │   ├── theos_backend.rs          # TheosBackend (make package / dylib; jailed vs jailbroken modes)
    │   ├── anathema_vm_backend.rs    # AnathemaVmBackend (xcodebuild по SSH в VM + забор артефакта)
    │   └── bazel_backend.rs          # BazelBackend (local toolchain или remote execution в VM)
    │
    ├── signing/                      # zsign, сертификаты, provisioning, инжект dylib
    │   ├── mod.rs
    │   ├── engine.rs                 # SigningEngine trait, PatchOptions, SignedArtifact
    │   ├── zsign_engine.rs           # ZsignEngine (вызов нативного zsign / zsign.exe)
    │   ├── ipa_archive.rs            # IpaArchive (zip-slip safe чтение Info.plist, repack/extract)
    │   ├── plist_patcher.rs          # PlistPatcher (крейт plist: Bundle ID, DisplayName, Version)
    │   └── provisioning.rs           # ProvisioningProfileInfo (извлечение XML из CMS-блоба .mobileprovision)
    │
    ├── device/                       # Нативный iOS-слой на крейте idevice (без Python)
    │   ├── mod.rs
    │   ├── manager.rs                # DeviceManager trait, DeviceInfo, ConnectionKind, InstallProgress
    │   ├── idevice_manager.rs        # IdeviceManager (usbmuxd listen, lockdownd, instproxy, syslog)
    │   ├── tunnel.rs                 # TunnelSession (iOS 17+: CoreDeviceProxy + RsdHandshake + RemoteXPC)
    │   ├── port_forward.rs           # PortForwardHandle (SSH на JB-девайс, debugserver/LLDB)
    │   └── deb_deployer.rs           # SshDebDeployer (russh SFTP upload .deb -> dpkg -i -> sbreload)
    │
    ├── vm/                           # Жизненный цикл headless QEMU/KVM + Anathema
    │   ├── mod.rs
    │   ├── controller.rs             # VmController trait, AnathemaVmConfig, VmLifecycleState
    │   ├── kvm_probe.rs              # Проверка /dev/kvm, nestedVirtualization, CPU flags
    │   ├── qemu_controller.rs        # QemuAnathemaController (headless CLI, PID/PGID, graceful stop)
    │   ├── qmp_client.rs             # QmpClient (JSON-протокол: query-status, system_powerdown, quit)
    │   ├── shared_dir.rs             # SharedDirTransport (VirtioFs | Plan9 | SftpTarSync)
    │   ├── ssh_client.rs             # SshBuildClient (russh 0.50+, стриминг stdout/stderr, SFTP)
    │   └── simulator_stream.rs       # #[cfg(feature = "simulator-vnc")] опциональный RFB/VNC клиент
    │
    └── ui/                           # GPUI Views и компоненты интерфейса
        ├── mod.rs
        ├── workspace.rs              # Корневой WorkspaceView (layout: toolbar, split, bottom panel)
        ├── toolbar.rs                # Селектор BuildProfile, DevicePicker, Build / Run / Stop, VM pill
        ├── sidebar_tree.rs           # Виртуализированное дерево проекта
        ├── tab_bar.rs                # Многовкладочная панель с индикатором dirty/errors
        ├── editor_pane.rs            # Контейнер активной вкладки + autocomplete/hover overlays
        ├── bottom_panel.rs           # Вкладки: Build Log | Syslog | Problems | VM Console | Terminal
        ├── log_console.rs            # Виртуализированная консоль (ANSI-базовый, поиск, фильтр, copy)
        ├── diagnostics_view.rs       # Таблица ошибок с переходом в файл:строка:колонка
        ├── device_picker.rs          # Поповер списка устройств (USB/Wi-Fi, iOS ver, tunnel badge)
        ├── signing_modal.rs          # Менеджер .p12 + .mobileprovision, инжект .dylib, override Bundle ID
        ├── vm_panel.rs               # Статус Anathema VM, Start/Stop/Snapshot, ресурсы CPU/RAM, KVM status
        ├── wsl_wizard_modal.rs       # Пошаговый мастер настройки WSL2 / .wslconfig / rootfs на Windows
        ├── settings_modal.rs         # Пути к zsign/xtool/Theos/Bazel/QEMU/SDK, тема, шрифт
        ├── command_palette.rs        # Быстрый поиск файлов и команд (Ctrl+P / Ctrl+Shift+P)
        ├── status_bar.rs             # Курсор, кодировка, язык, LSP status, активный профиль
        └── toast_host.rs             # Уведомления об ошибках/успехе без модального спама
```

> **Правило границ:** `src/ui/` не импортирует `idevice`, `russh`, `zip`, `nix` или `windows` напрямую. Вся работа идёт через сервисы, хранящиеся в `AppState` / `WorkspaceView` как `Arc<dyn Trait>`.

---

## 3. `Cargo.toml` манифест

> **Критично для DeepSeek-V4.1-Flash-1214:** Перед первой сборкой сверить `rev` крейтов `gpui` / `gpui_platform` с `reference/zed_Cargo.toml`, а точные названия фич `idevice` — с `reference/idevice_README.md`. При конфликте ABI `tree-sitter` с одной из грамматик — опустить `tree-sitter` до версии, требуемой этой грамматикой (`0.25.x` / `0.26.x`), НЕ переписывая архитектуру `SyntaxEngine`.

```toml
[package]
name = "kyo-ide"
version = "0.1.0"
edition = "2024"
license = "MIT OR Apache-2.0"
description = "Native Rust + GPUI cross-platform iOS IDE for Linux and Windows (no Mac required)"
build = "build.rs"

[lib]
name = "kyo_ide"
path = "src/lib.rs"

[[bin]]
name = "kyo-ide"
path = "src/main.rs"

[features]
default = ["desktop"]
desktop = []
# Опциональный стрим экрана iOS Simulator по RFB/VNC внутри панели IDE.
# По умолчанию выключен, чтобы удерживать бинарник в бюджете 30–50 МБ.
simulator-vnc = []

[dependencies]
# --- UI / GPU-рендеринг ---
# ВНИМАНИЕ: зафиксировать точный rev из reference/zed_Cargo.toml (или версию crates.io).
# Если выбранная ревизия Zed выделяет платформенный слой в gpui_platform — добавить его здесь.
gpui = { git = "https://github.com/zed-industries/zed", rev = "PIN_FROM_REFERENCE_ZED_CARGO_TOML" }
# gpui_platform = { git = "https://github.com/zed-industries/zed", rev = "PIN_FROM_REFERENCE_ZED_CARGO_TOML" }

# --- Асинхронность и мост Tokio <-> GPUI ---
tokio = { version = "1.44", features = [
    "rt-multi-thread",
    "process",
    "io-util",
    "sync",
    "time",
    "fs",
    "net",
    "macros",
] }
tokio-util = { version = "0.7", features = ["sync", "codec"] }
futures-util = "0.3"
async-trait = "0.1"
flume = "0.11"                       # Executor-agnostic async MPMC канал (Tokio <-> GPUI)
parking_lot = "0.12"                 # Быстрые non-async lock'и для мелких буферов/реестров

# --- Редактор текста и подсветка синтаксиса ---
ropey = "1.6.1"                      # Rope-буфер текста с O(log N) UTF-16 <-> byte конверсией
unicode-segmentation = "1.12"        # Навигация по графемам (emoji, кириллица, комбинирующие знаки)
smallvec = "1.14"                    # Минимизация аллокаций для spans и курсоров
tree-sitter = "0.27.2"               # Сверить ABI с версиями грамматик ниже при cargo check
tree-sitter-swift = "0.7.4"
tree-sitter-objc = "3.0.2"
tree-sitter-c = "0.24"
tree-sitter-cpp = "0.23"
tree-sitter-starlark = "1.3.0"
tree-sitter-json = "0.24"
tree-sitter-toml-ng = "0.7"
tree-sitter-bash = "0.23"

# --- LSP и сериализация ---
lsp-types = "0.97.0"
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
toml = "0.8"
yaml_serde = "0.10"                  # Активно поддерживаемая замена архивного serde_yaml (для xtool.yml)
plist = "1.7"                        # Чтение/патчинг Info.plist и XML внутри .mobileprovision
zip = { version = "2.2", default-features = false, features = ["deflate"] }

# --- Нативный iOS-слой (чистый Rust, без Python!) ---
# Сверить точные имена features по reference/idevice_README.md.
# Используется backend "ring", чтобы избежать зависимости от системного OpenSSL на Windows.
idevice = { version = "0.1", default-features = false, features = [
    "ring",
    "usbmuxd",
    "installation_proxy",
    "syslog_relay",
    "core_device_proxy",
    "rsd",
    "debug_proxy",
    "house_arrest",
    "misagent",
] }

# --- SSH / SFTP для Anathema macOS VM и джейлбрейкнутых устройств (.deb) ---
# В russh >= 0.50 модуль russh-keys встроен как russh::keys (отдельный крейт НЕ добавлять!).
russh = "0.50.1"
russh-sftp = "2.1"

# --- Файловая система, поиск, утилиты ---
notify = "8.0"
notify-debouncer-mini = "0.6"
ignore = "0.4"                       # .gitignore-aware обход дерева проекта
regex = "1.11"                       # Парсинг вывода компиляторов, фильтры syslog
memchr = "2.7"
which = "7.0"
directories = "6.0"                  # XDG dirs (Linux) / AppData (Windows)
uuid = { version = "1.16", features = ["v4", "serde"] }
semver = { version = "1.0", features = ["serde"] }
chrono = { version = "0.4", features = ["serde"] }
sha2 = "0.10"                        # Проверка SHA-256 rootfs-образа WSL2 и кеша артефактов
hex = "0.4"
bytes = "1.10"
url = "2.5"                          # file:// URI <-> HostPath/EnvPath для LSP

# --- Безопасность секретов ---
# В keyring 4.2 дефолтная фича "v1" автоматически выбирает zbus-secret-service на Linux
# и Windows Credential Manager на Windows (старые фичи sync-secret-service / windows-native из v3 НЕ использовать!).
keyring = { version = "4.2", default-features = false, features = ["v1"] }
zeroize = { version = "1.8", features = ["derive"] }

# --- Ошибки и диагностика ---
thiserror = "2.0"
anyhow = "1.0"
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter", "fmt"] }
tracing-appender = "0.2"

# --- Платформенно-специфичные зависимости ---
[target.'cfg(unix)'.dependencies]
nix = { version = "0.29", features = ["signal", "process", "user", "fs"] }
libc = "0.2"

[target.'cfg(windows)'.dependencies]
windows = { version = "0.59", features = [
    "Win32_Foundation",
    "Win32_Security",
    "Win32_System_Console",
    "Win32_System_JobObjects",
    "Win32_System_Threading",
] }

[build-dependencies]
# На Windows можно добавить winres только под cfg(windows), чтобы встроить иконку .exe.

[dev-dependencies]
tempfile = "3.17"
tokio = { version = "1.44", features = ["test-util"] }

[profile.release]
opt-level = 3
lto = "thin"
codegen-units = 1
panic = "abort"
strip = "symbols"

[profile.dev]
opt-level = 1                        # Ускоряет дерево/парсинг и GPUI-рендер в debug-режиме
```

> **Примечание по `gpui_platform`:** В некоторых свежих ревизиях Zed инициализация окна идёт через `gpui_platform::application().run(...)`, а в других — через `gpui::Application::new().run(...)`. Конкретный вызов инкапсулируется **только** в `src/main.rs` (5 строк), остальной код зависит только от типов `gpui::*`.

---

## 4. Архитектура GPUI, State Management и мост Tokio <-> GPUI

### 4.1. Дерево владения сущностями (`Entity<T>`)

```mermaid
flowchart TD
    App["gpui::App (глобальный контекст UI-потока)"]
    App --> GlobalTokio["GlobalTokio (TokioBridge: Runtime Handle)"]
    App --> AppState["Global AppState (Arc<dyn BuildEnvironment>, Arc<dyn DeviceManager>, Arc<dyn SigningEngine>, Arc<dyn VmController>, Arc<dyn SecretStore>, ConfigStore, CancellationRegistry)"]
    App --> Workspace["Entity<WorkspaceView> (root Window view)"]

    Workspace --> Toolbar["Entity<ToolbarView>"]
    Workspace --> Sidebar["Entity<SidebarTreeView>"]
    Workspace --> TabBar["Entity<TabBarView>"]
    Workspace --> EditorPane["Entity<EditorPaneView>"]
    Workspace --> BottomPanel["Entity<BottomPanelView>"]
    Workspace --> StatusBar["Entity<StatusBarView>"]
    Workspace --> Overlays["Entity<CommandPaletteView> / Modals / ToastHost"]

    EditorPane --> DocCache["HashMap<DocumentId, Entity<DocumentState>>"]
    EditorPane --> ActiveEditor["Entity<EditorView>"]
    BottomPanel --> BuildLog["Entity<LogConsoleView> (Build)"]
    BottomPanel --> SyslogView["Entity<LogConsoleView> (Syslog)"]
    BottomPanel --> Diagnostics["Entity<DiagnosticsView>"]
    BottomPanel --> VmConsole["Entity<LogConsoleView> (VM Serial/SSH)"]
```

**Правила владения:**
- **Никаких циклических сильных ссылок:** дочерние `Entity<T>` не хранят `Entity<WorkspaceView>`. Для уведомления родителя используются `cx.emit(SomeEvent)` (`impl EventEmitter<SomeEvent>`) и подписки `cx.subscribe(...)`, хранимые в `Vec<Subscription>` внутри родителя.
- **Сервисы I/O — только `Arc<dyn Trait + Send + Sync>`** внутри `AppState`: они stateless относительно UI (не держат `Entity<T>`). Общение обратно в UI — только через `flume::Sender<UiEvent>`.

### 4.2. Мост `TokioBridge` (`src/app/tokio_bridge.rs`)

GPUI использует собственный `smol`-совместимый foreground executor. Прямой вызов `tokio::time::sleep` или `tokio::sync::mpsc::Receiver::recv` внутри `cx.spawn` вызовет панику `"there is no reactor running"`. Поэтому весь Tokio-код запускается строго через `TokioBridge`:

```rust
use std::future::Future;
use gpui::{App, Global, Task};
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::task::JoinHandle;

pub struct GlobalTokio {
    // Option чтобы корректно завершить runtime через shutdown_timeout при выходе.
    runtime: Option<Runtime>,
    handle: Handle,
}

impl Global for GlobalTokio {}

impl GlobalTokio {
    pub fn init(cx: &mut App) {
        let runtime = Builder::new_multi_thread()
            .worker_threads(4.min(std::thread::available_parallelism().map_or(2, |n| n.get())))
            .thread_name("kyo-tokio")
            .enable_all()
            .build()
            .expect("failed to build Tokio runtime"); // единственное допустимое ожидание на старте
        let handle = runtime.handle().clone();
        cx.set_global(Self {
            runtime: Some(runtime),
            handle,
        });
    }

    pub fn handle(cx: &App) -> Handle {
        cx.global::<Self>().handle.clone()
    }

    /// Запускает Future на пуле Tokio. Если возвращённый gpui::Task отброшен —
    /// фоновая задача Tokio отменяется через abort().
    pub fn spawn<F, R>(cx: &App, fut: F) -> Task<Result<R, tokio::task::JoinError>>
    where
        F: Future<Output = R> + Send + 'static,
        R: Send + 'static,
    {
        let join: JoinHandle<R> = cx.global::<Self>().handle.spawn(fut);
        let abort_handle = join.abort_handle();
        cx.background_executor().spawn(async move {
            let _guard = AbortOnDrop(abort_handle);
            join.await
        })
    }

    pub fn spawn_detached<F>(cx: &App, fut: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        cx.global::<Self>().handle.spawn(fut)
    }

    pub fn shutdown(&mut self) {
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_timeout(std::time::Duration::from_secs(3));
        }
    }
}

struct AbortOnDrop(tokio::task::AbortHandle);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}
```

### 4.3. Поток данных `Background -> UI` (без блокировок и фризов 120 FPS)

```rust
// src/runtime/coalescer.rs
#[derive(Debug, Clone)]
pub enum UiEvent {
    BuildLogBatch(Vec<LogEntry>),
    SyslogBatch(Vec<LogEntry>),
    VmLogBatch(Vec<LogEntry>),
    BuildStateChanged(BuildPhase),
    DeviceEvent(DeviceWatchEvent),
    VmStateChanged(VmLifecycleState),
    LspDiagnosticsUpdated { path: HostPath, diagnostics: Vec<UiDiagnostic> },
    LspStatusChanged(LspStatus),
    FileTreeChanged(Vec<HostPath>),
    Toast(ToastMessage),
}

/// Потребитель в главном потоке GPUI (запускается один раз в WorkspaceView::new).
pub fn start_ui_event_pump(
    rx: flume::Receiver<UiEvent>,
    cx: &mut Context<WorkspaceView>,
) {
    cx.spawn(async move |this, cx| {
        while let Ok(first) = rx.recv_async().await {
            let mut batch = Vec::with_capacity(64);
            batch.push(first);
            // Неблокирующе добираем всё, что уже накопилось в канале (до 512 событий).
            while batch.len() < 512 {
                match rx.try_recv() {
                    Ok(ev) => batch.push(ev),
                    Err(_) => break,
                }
            }
            let alive = this.update(cx, |workspace, cx| {
                workspace.apply_ui_events(batch, cx);
            });
            if alive.is_err() {
                break;
            }
        }
    })
    .detach();
}
```

**Регулировка частоты логов (producer side):**  
Для `syslog_relay`, stdout компиляторов и вывода QEMU создаётся отдельный `LogBatcher` на стороне Tokio с `tokio::time::interval(Duration::from_millis(24))` (~40 обновлений/сек при шторме логов, 0 обновлений в простое). Накопленные строки (`<= 512` за батч) отправляются одним `UiEvent::SyslogBatch(Vec<LogEntry>)`. При переполнении ограниченного канала `flume::bounded(2048)` для `syslog` старые debug-сообщения отбрасываются с увеличением счётчика `dropped_count`, который выводится бейджем в UI (`+142 lines dropped`).

### 4.4. Модель буфера логов `LogRingBuffer`

- Хранится на стороне UI внутри `Entity<LogConsoleView>`.
- Структура: `VecDeque<LogEntry>` фиксированной максимальной ёмкости (`50_000` строк для Build/VM, `50_000` строк для Syslog).
- При `len() > cap` удаляются самые старые строки спереди (`pop_front`), счётчик `evicted_lines` инкрементируется для стабильного скролл-индекса.
- Рендерится через GPUI `uniform_list` / виртуализированный диапазон `[first_visible_row..last_visible_row]`, высота строки фиксированная (`line_height = 18.0 px`).

---

## 5. Архитектура кастомного редактора кода (Rope + Tree-sitter + Logos + LSP)

### 5.1. Структура `DocumentState` (`src/editor/state.rs`)

Один открытый файл = одна `Entity<DocumentState>`, разделяемая между вкладками в сплитах (если позже добавится split-editor).

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DocumentId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanguageId {
    Swift,
    ObjectiveC,
    ObjectiveCpp,
    C,
    Cpp,
    Logos,        // .x, .xi -> ObjC + Logos overlay
    LogosCpp,     // .xm, .xmi -> ObjC++ + Logos overlay
    Starlark,     // BUILD, BUILD.bazel, *.bzl, MODULE.bazel
    Json,
    Toml,
    PlistXml,     // Info.plist, *.entitlements
    Makefile,
    Shell,
    PlainText,
}

pub struct DocumentState {
    pub id: DocumentId,
    pub path: HostPath,
    pub language: LanguageId,
    pub buffer: RopeBuffer,
    pub version: i32,                  // Монотонно растёт для LSP didChange
    pub saved_version: i32,            // is_dirty() == (version != saved_version)
    pub history: UndoStack,
    pub syntax: SyntaxEngine,
    pub diagnostics: Vec<UiDiagnostic>,
    pub logos_map: Option<LogosSourceMap>,
    pub pending_lsp_sync: Option<gpui::Task<()>>, // Дебаунс 120ms
    pub line_ending: LineEnding,       // Lf | CrLf
}
```

### 5.2. `RopeBuffer` (`src/editor/buffer.rs`) и конвертация позиций

- Основа: `ropey::Rope`.
- Обязательные операции:
  - `replace_byte_range(&mut self, byte_range: Range<usize>, insert: &str) -> TextEditDelta` — возвращает `(old_start_point, old_end_point, new_end_point, start_byte, old_end_byte, new_end_byte)` для мгновенной подачи в `tree_sitter::InputEdit`.
  - `line_count() -> usize`
  - `line_slice_str(line_idx: usize) -> Cow<'_, str>` (без копирования строки при отсутствии пересечения чанков, когда возможно).
  - `char_to_byte(char_idx: usize) -> usize`, `byte_to_char(byte_idx: usize) -> usize`.
- **LSP-координаты (`src/editor/lsp_sync.rs`):**
  - По умолчанию `lsp_types::Position { line, character }` использует **UTF-16 code units**.
  - `byte_to_lsp_pos(rope: &Rope, byte_idx: usize, encoding: PositionEncoding) -> lsp_types::Position`:
    - `line = rope.byte_to_line(byte_idx)`
    - `line_start_char = rope.line_to_char(line)`
    - `target_char = rope.byte_to_char(byte_idx)`
    - Если `encoding == Utf16`: `character = rope.char_to_utf16_cu(target_char) - rope.char_to_utf16_cu(line_start_char)`.
    - Если `encoding == Utf8`: `character = byte_idx - rope.line_to_byte(line)`.
  - `lsp_pos_to_byte(rope: &Rope, pos: lsp_types::Position, encoding: PositionEncoding) -> Option<usize>` — с безопасным clamping к концу строки/файла, чтобы stale-диагностики после быстрой правки никогда не паниковали.

### 5.3. Инкрементальный `SyntaxEngine` + двухслойная поддержка `Logos`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HighlightKind {
    Normal,
    Keyword,
    Type,
    Function,
    Method,
    Property,
    Variable,
    Parameter,
    String,
    Number,
    Comment,
    Operator,
    Punctuation,
    Attribute,         // @State, @main, @available
    Preprocessor,      // #import, #include, #if
    LogosDirective,    // %hook, %end, %orig, %new, %group, %init, %ctor, %dtor, %c, %hookf, %log, %property, %subclass, %config
    LogosClassName,    // Идентификатор сразу после %hook / %subclass / %c(...)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightSpan {
    pub byte_range: std::ops::Range<usize>,
    pub kind: HighlightKind,
}

pub struct SyntaxEngine {
    language: LanguageId,
    parser: tree_sitter::Parser,
    tree: Option<tree_sitter::Tree>,
    query: Option<tree_sitter::Query>,
    cached_version: i32,
}
```

**Двухслойный парсинг для `Logos` (`.x`, `.xm`, `.xi`, `.xmi`):**
1. Слой 1: `tree_sitter_objc` (для `.x`/`.xi`) или `tree_sitter_objc` + fallback на `tree_sitter_cpp` (для `.xm`/`.xmi`). Инкрементальное обновление через `tree.edit(&input_edit)` + `parser.parse_with_options(...)` напрямую из чанков `ropey::Rope` (без `rope.to_string()` на каждое нажатие клавиши!).
2. Слой 2 (`src/editor/logos.rs` — `LogosScanner`): линейный zero-copy сканер видимых строк + контекст блоков `%hook ... %end` / `%group ... %end`. Подсвечивает макросы Logos (`%hook`, `%orig`, `%new`, `%group`, `%init`, `%ctor`, `%dtor`, `%subclass`, `%hookf`, `%c`, `%log`, `%property`, `%config`, `%end`) с **более высоким приоритетом**, перезаписывая ошибочные `ERROR`-спаны от `%` в `tree-sitter-objc`.
3. **Защита от фризов на огромных файлах:** если файл `> 2 МБ` или `> 50_000` строк, подсветка и парсинг переходят в режим viewport-only regex/Logos без полного AST-репарса, а лимит времени `parser.set_timeout_micros(8_000)` не даёт заблокировать кадр.
4. **Интеграция с `sourcekit-lsp` для `Logos` (`LogosSourceMap`):**
   - `sourcekit-lsp` не понимает директивы `%hook` / `%orig` напрямую.
   - В Фазе 4 реализуется `LogosSourceMap`: для `.x`/`.xm` перед отправкой в LSP (или при фильтрации) строки с директивами `%...` либо заменяются пустыми/эквивалентными заглушками ObjC той же длины строки, либо (минимальный гарантированный контракт Фазы 4) диагностические сообщения от `sourcekit-lsp`, попадающие на строки с `%`-директивами или содержащие ошибку парсинга `%`, помечаются как `suppressed_by_logos = true` и не засоряют редактор.

### 5.4. Рендеринг `EditorView` в GPUI

- **Многокурсорность и выделение:** `CursorSet` хранит отсортированный непересекающийся `SmallVec<[Selection; 4]>`, где `Selection { anchor: usize, head: usize, preferred_col_px: Option<f32> }` (байтовые смещения, всегда выровненные по границе графемы через `unicode_segmentation`).
- **Ввод текста и IME:** `EditorView` реализует `gpui::EntityInputHandler` (методы `text_for_range`, `selected_text_range`, `marked_text_range`, `replace_text_in_range`, `replace_and_mark_text_in_range`, `bounds_for_range`) — это гарантирует корректную работу кириллицы, dead keys, AltGr и IME на Linux и Windows.
- **Конвейер одного кадра (бюджет `<= 8.33 мс`):**
  1. Вычислить `visible_lines = first_line..(first_line + viewport_lines + 2)`.
  2. Для каждой строки из `visible_lines` запросить `HighlightSpan` (только пересекающиеся с байтовым диапазоном этой строки) и `UiDiagnostic` (из индекса по номеру строки `BTreeMap<u32, Vec<UiDiagnostic>>`).
  3. Сформировать `TextRun`-массив для `window.text_system().shape_line(...)` с кешированием `ShapedLine` по `(line_idx, doc_version, width_bucket)`.
  4. Нарисовать: фон активной строки -> выделения -> текст -> волнистые линии диагностик (squiggles через `window.paint_path` или повторяющийся сегмент) -> курсоры -> номер строки в gutter + точки ошибок/предупреждений.
  5. Поверх (через `deferred()` в GPUI) отрисовать всплывающий `AutocompletePopup` или `HoverPopover`, привязанный к координатам курсора.

---

## 6. Точные контракты модулей (Трейты, структуры, сигнатуры)

> **Правило для кодогенератора:** Сигнатуры ниже — неизменяемый контракт между модулями. Нельзя менять имена методов, типы параметров или возвращаемые типы без явного обновления этого файла.

### 6.1. Ошибки и общие типы (`src/error.rs`, `src/types.rs`)

```rust
// src/types.rs
use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HostPath(pub PathBuf);

impl HostPath {
    pub fn as_path(&self) -> &Path { &self.0 }
    pub fn join(&self, rel: impl AsRef<Path>) -> Self { Self(self.0.join(rel)) }
    pub fn to_lossy_string(&self) -> String { self.0.to_string_lossy().into_owned() }
}

/// POSIX-путь внутри BuildEnvironment (Linux host или WSL2).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EnvPath(pub String);

/// POSIX-путь внутри гостевой macOS 27 VM (Anathema).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VmPath(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceId(pub String); // UDID

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CertId(pub Uuid);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProfileId(pub Uuid);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BuildProfile {
    Xtool,
    Theos,
    AnathemaVm,
    Bazel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BuildConfiguration {
    Debug,
    Release,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProjectKind {
    Xtool,
    Theos,
    Xcode,
    Bazel,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogStreamKind {
    BuildStdout,
    BuildStderr,
    Syslog,
    VmSerial,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fault,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    pub timestamp_ms: i64,
    pub stream: LogStreamKind,
    pub level: LogLevel,
    pub process: Option<String>,
    pub message: String,
}
```

```rust
// src/error.rs
use thiserror::Error;

pub type KyoResult<T> = Result<T, KyoError>;

#[derive(Debug, Error)]
pub enum KyoError {
    #[error("[{code}] Platform error: {message}")]
    Platform { code: &'static str, message: String },

    #[error("[{code}] WSL2 error: {message}")]
    Wsl { code: &'static str, message: String, remediation: Option<String> },

    #[error("[{code}] Build failed: {message}")]
    Build { code: &'static str, message: String, exit_code: Option<i32> },

    #[error("[{code}] Signing failed (zsign): {message}")]
    Signing { code: &'static str, message: String },

    #[error("[{code}] Device error ({udid:?}): {message}")]
    Device { code: &'static str, udid: Option<String>, message: String },

    #[error("[{code}] VM error: {message}")]
    Vm { code: &'static str, message: String },

    #[error("[{code}] LSP error: {message}")]
    Lsp { code: &'static str, message: String },

    #[error("[{code}] Secret store error: {message}")]
    Secret { code: &'static str, message: String },

    #[error("[{code}] Config error: {message}")]
    Config { code: &'static str, message: String },

    #[error("[{code}] Path traversal or unsafe archive entry rejected: {path}")]
    UnsafePath { code: &'static str, path: String },

    #[error("Operation cancelled")]
    Cancelled,

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl KyoError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    /// Человекочитаемая подсказка для Toast / модального окна ошибки.
    pub fn remediation_hint(&self) -> Option<&str> {
        match self {
            Self::Wsl { remediation, .. } => remediation.as_deref(),
            Self::Device { code: "DEV_USBMUX_UNAVAILABLE", .. } => Some(
                "Linux: sudo systemctl start usbmuxd. Windows: установите Apple Devices / iTunes (Apple Mobile Device Service).",
            ),
            Self::Device { code: "DEV_DDI_MISSING", .. } => Some(
                "Включите Developer Mode на iPhone (Settings -> Privacy & Security -> Developer Mode).",
            ),
            Self::Vm { code: "VM_NO_KVM", .. } => Some(
                "Linux: проверьте /dev/kvm и группу kvm. Windows 11: включите nestedVirtualization=true в .wslconfig и перезапустите WSL (wsl --shutdown).",
            ),
            _ => None,
        }
    }
}
```

### 6.2. Платформа и гибридное окружение (`src/platform/`)

```rust
// src/platform/path_translator.rs
use crate::error::KyoResult;
use crate::types::{EnvPath, HostPath};

/// Чистая, детерминированная трансляция путей между хостом и BuildEnvironment.
/// - Linux host: identity (/home/u/App <-> /home/u/App).
/// - Windows host -> WSL2: C:\Users\u\App <-> /mnt/c/Users/u/App,
///   UNC \\wsl.localhost\<distro>\home\... <-> /home/...
pub trait PathTranslator: Send + Sync {
    fn host_to_env(&self, host: &HostPath) -> KyoResult<EnvPath>;
    fn env_to_host(&self, env: &EnvPath) -> KyoResult<HostPath>;
    fn host_uri_to_env_uri(&self, host_uri: &url::Url) -> KyoResult<url::Url>;
    fn env_uri_to_host_uri(&self, env_uri: &url::Url) -> KyoResult<url::Url>;
}

pub struct IdentityTranslator;

pub struct WslPathTranslator {
    pub distro_name: String, // например "KyoLinux" или "Ubuntu-24.04"
}
```

Правила для `WslPathTranslator`:
- `C:\Foo\Bar` (или `c:/Foo/Bar`) -> `/mnt/c/Foo/Bar`.
- `/mnt/c/Foo/Bar` -> `C:\Foo\Bar`.
- `\\wsl.localhost\<distro>\path\to\file` -> `/path/to/file`.
- `/home/kyo/...` (не под `/mnt/<letter>`) -> `\\wsl.localhost\<distro>\home\kyo\...`.
- Экранирование пробелов и спецсимволов при формировании команд происходит **только** через массив аргументов `Command::args(...)`, никогда через ручную склейку строки в `sh -c`.

```rust
// src/platform/environment.rs
use std::collections::BTreeMap;
use std::time::Duration;
use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use crate::error::KyoResult;
use crate::platform::path_translator::PathTranslator;
use crate::types::EnvPath;

#[derive(Debug, Clone)]
pub struct CommandSpec {
    pub program: String,                // например "xtool", "make", "qemu-system-x86_64"
    pub args: Vec<String>,
    pub cwd: Option<EnvPath>,
    pub env: BTreeMap<String, String>,
    pub env_remove: Vec<String>,
    pub stdin_piped: bool,
    /// Индексы аргументов, которые нужно заменить на "***" в логах (например пароль .p12).
    pub secret_arg_indices: Vec<usize>,
}

impl CommandSpec {
    pub fn redacted_display(&self) -> String { /* заменяет args[i] на "***" */ }
}

#[derive(Debug, Clone)]
pub enum OutputLine {
    Stdout(String),
    Stderr(String),
}

#[derive(Debug, Clone)]
pub struct ExitSummary {
    pub exit_code: Option<i32>,
    pub duration: Duration,
    pub was_cancelled: bool,
}

#[derive(Debug, Clone)]
pub struct EnvCapabilities {
    pub os_label: String,               // "linux-host" | "windows-wsl2:<distro>"
    pub has_kvm: bool,
    pub kvm_writable: bool,
    pub has_xtool: bool,
    pub has_theos: bool,
    pub has_swift: bool,
    pub has_sourcekit_lsp: bool,
    pub has_bazel: bool,
    pub has_qemu: bool,
    pub wsl_ip: Option<String>,         // На Windows: IP eth0 внутри WSL2 для fallback SSH/VM
}

/// Абстракция запуска дочерних процессов (stderr/stdout стриминг + гарантированный kill дерева).
pub struct SpawnedProcess {
    pub stdout_rx: tokio::sync::mpsc::Receiver<OutputLine>,
    pub wait_handle: tokio::task::JoinHandle<KyoResult<ExitSummary>>,
    pub stdin: Option<tokio::process::ChildStdin>,
    /// Используется для корректного killpg на Linux/WSL2 и TerminateJobObject на Windows.
    pub supervisor: std::sync::Arc<ProcessSupervisorHandle>,
}

#[async_trait]
pub trait BuildEnvironment: Send + Sync {
    fn translator(&self) -> &dyn PathTranslator;
    fn is_wsl(&self) -> bool;

    async fn probe_capabilities(&self, cancel: CancellationToken) -> KyoResult<EnvCapabilities>;

    /// Выполняет короткую утилитарную команду и возвращает (exit_code, stdout, stderr).
    async fn run_capture(
        &self,
        spec: CommandSpec,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> KyoResult<(i32, String, String)>;

    /// Запускает долгую команду (сборка, QEMU, LSP) со стримингом строк и отменой.
    async fn spawn_streaming(
        &self,
        spec: CommandSpec,
        cancel: CancellationToken,
    ) -> KyoResult<SpawnedProcess>;

    /// Преобразование пути и проверка существования файла внутри окружения.
    async fn file_exists(&self, path: &EnvPath, cancel: CancellationToken) -> KyoResult<bool>;

    /// Определяет директорию кеша/toolchain внутри окружения (например ~/.kyoide).
    async fn env_home_dir(&self, cancel: CancellationToken) -> KyoResult<EnvPath>;
}

pub struct HostUnixEnvironment { /* ... */ }

pub struct WindowsWslEnvironment {
    pub distro_name: String,
    pub translator: WslPathTranslator,
    pub wrapper_script_env_path: EnvPath, // /usr/local/lib/kyoide/wsl-exec-wrapper.sh
}
```

**Контракт `wsl_bootstrap.rs` (только Windows, но структуры кроссплатформенные для UI-мастера):**

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WslHealthReport {
    pub wsl_installed: bool,
    pub wsl_version: Option<String>,
    pub wsl_is_v2_default: bool,
    pub distro_present: bool,
    pub distro_name: String,
    pub wslconfig_path: HostPath,
    pub nested_virtualization_enabled: bool,
    pub localhost_forwarding_enabled: bool,
    pub configured_memory_gb: Option<u32>,
    pub configured_processors: Option<u32>,
    pub kvm_present_in_wsl: bool,
    pub kvm_writable_in_wsl: bool,
}

#[derive(Debug, Clone)]
pub struct WslConfigPatch {
    pub nested_virtualization: bool,    // true
    pub localhost_forwarding: bool,     // true
    pub memory_gb: Option<u32>,         // например min(host_ram/2, 24)
    pub processors: Option<u32>,        // например max(host_cores - 2, 4)
}

#[async_trait]
pub trait WslBootstrapService: Send + Sync {
    async fn inspect(&self, distro_name: &str) -> KyoResult<WslHealthReport>;
    /// Идемпотентно обновляет секцию [wsl2] в %USERPROFILE%\.wslconfig с сохранением чужих ключей и .bak копией.
    async fn patch_wslconfig(&self, patch: &WslConfigPatch) -> KyoResult<HostPath>;
    /// Выполняет `wsl --import <distro> <install_dir> <rootfs_tar> --version 2` с прогрессом.
    async fn import_distro(
        &self,
        distro_name: &str,
        install_dir: &HostPath,
        rootfs_archive: &HostPath,
        expected_sha256: Option<&str>,
        progress_tx: flume::Sender<String>,
        cancel: CancellationToken,
    ) -> KyoResult<()>;
    async fn shutdown_wsl(&self) -> KyoResult<()>;
}
```

> **Деталь реализации `WindowsWslEnvironment`:** Все запуски `wsl.exe` на Windows обязаны выставлять `creation_flags(0x0800_0000)` (`CREATE_NO_WINDOW`) и привязываться к Win32 Job Object с `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. Чтобы гарантированно убить дочерние процессы *внутри* Linux-ядра WSL2 при отмене сборки, `wsl.exe` запускает `scripts/wsl-exec-wrapper.sh <pgid_file> <cmd> <args...>`, который пишет `$$` (PGID после `setsid`) в `<pgid_file>` и делает `exec`. При отмене вызывается `wsl.exe -d <distro> -- kill -TERM -<pgid>`, через `2 с` — `kill -KILL -<pgid>`.

### 6.3. Оркестратор сборок и 4 профиля (`src/build/`)

```rust
// src/build/backend.rs
use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use crate::error::KyoResult;
use crate::platform::environment::BuildEnvironment;
use crate::types::{BuildConfiguration, BuildProfile, HostPath, LogEntry, ProjectKind};
use crate::vm::controller::VmController;

#[derive(Debug, Clone)]
pub struct ProjectManifest {
    pub root: HostPath,
    pub name: String,
    pub kind: ProjectKind,
    pub default_profile: BuildProfile,
    pub bundle_id: Option<String>,
    pub targets: Vec<String>,
    pub entry_file: Option<HostPath>,   // например Package.swift, Makefile, MODULE.bazel
    pub has_storyboard_or_xib: bool,
}

#[derive(Debug, Clone)]
pub enum TheosDeployMode {
    /// Сборка .deb и установка по SSH / iproxy на джейлбрейкнутое устройство.
    JailbrokenDeb {
        use_rootless_scheme: bool,
        respring_command: Option<String>, // например "sbreload"
    },
    /// Сборка .dylib и автоматический инжект в целевой .ipa через zsign (Sideload).
    JailedSideloadInject {
        target_ipa: HostPath,
        weak_load: bool,
        dylib_name_override: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct BuildRequest {
    pub manifest: ProjectManifest,
    pub profile: BuildProfile,
    pub configuration: BuildConfiguration,
    pub target: Option<String>,
    pub output_dir: HostPath,
    pub theos_mode: Option<TheosDeployMode>,
    pub bazel_remote_in_vm: bool,
    pub extra_args: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum BuildArtifact {
    Ipa { path: HostPath, bundle_id: Option<String> },
    AppBundle { path: HostPath, bundle_id: Option<String> },
    Deb { path: HostPath, package_id: Option<String> },
    Dylib { path: HostPath, inject_plan: TheosDeployMode },
}

#[derive(Debug, Clone)]
pub enum BuildPhase {
    Idle,
    CheckingEnvironment,
    EnsuringVm,
    SyncingProjectToVm,
    Compiling { profile: BuildProfile },
    Signing { tool: &'static str },
    InjectingTweak { dylib: HostPath },
    Deploying { device_name: String },
    Launching { bundle_id: String },
    Succeeded { elapsed_ms: u64 },
    Failed { message: String },
    Cancelled,
}

pub struct BuildContext<'a> {
    pub env: &'a dyn BuildEnvironment,
    pub vm: &'a dyn VmController,
    pub log_tx: flume::Sender<LogEntry>,
    pub diag_tx: flume::Sender<ParsedCompilerDiagnostic>,
    pub phase_tx: flume::Sender<BuildPhase>,
    pub cancel: CancellationToken,
}

#[async_trait]
pub trait BuildBackend: Send + Sync {
    fn profile(&self) -> BuildProfile;
    fn display_name(&self) -> &'static str;
    /// Проверяет, установлен ли тулчейн и подходит ли проект.
    async fn check_ready(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<()>;
    async fn build(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<BuildArtifact>;
    async fn clean(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<()>;
}
```

**Специфика 4 бэкендов (обязательное поведение):**

| Бэкенд | Команда / Протокол | Ожидаемый артефакт | Особенности |
| :--- | :--- | :--- | :--- |
| **`XtoolBackend`** | `xtool dev build --ipa` (в `EnvPath` корня проекта; сверить флаги с `reference/xtool_help.txt`, добавить `-c release` для `Release`). | `BuildArtifact::Ipa` (`./xtool/<Name>.ipa` скопированный в `output_dir`) | Не вызывать `xtool dev` без `build --ipa`, иначе `xtool` попытается подписать и поставить в обход `zsign`+`idevice`. |
| **`TheosBackend`** | `make package FINALPACKAGE=1` (или `THEOS_PACKAGE_SCHEME=rootless`) для `JailbrokenDeb`; `make` с извлечением скомпилированного `.dylib` из `.theos/obj/...` для `JailedSideloadInject`. | `BuildArtifact::Deb` или `BuildArtifact::Dylib` | Парсит `control` (`Package:`) и `Makefile` (`TWEAK_NAME`). Проверить `THEOS` env var в `BuildEnvironment`. |
| **`AnathemaVmBackend`** | 1) `vm.ensure_running()` 2) `vm.sync_project(...)` 3) По SSH (`russh`): `xcodebuild -project/-workspace ... -configuration ... -sdk iphoneos CODE_SIGNING_REQUIRED=NO CODE_SIGNING_ALLOWED=NO CODE_SIGN_IDENTITY="" CONFIGURATION_BUILD_DIR=<vm_out> build` 4) Забор `.app` и упаковка в unsigned `.ipa` (`Payload/<Name>.app`) через `IpaArchive` на хосте. | `BuildArtifact::Ipa` (или `AppBundle`) | Подписывается **только на хосте** через `zsign` (не внутри VM!). Для CocoaPods при наличии `Podfile` поддерживает опциональный шаг `pod install`. |
| **`BazelBackend`** | Локально: `bazel build <target>` через `BuildEnvironment`. При `bazel_remote_in_vm = true`: запускает/проверяет remote-сборщик или `xcode`/apple toolchain через SSH в Anathema VM (либо `--remote_executor=grpc://<vm_addr>:<port>`). | `BuildArtifact::Ipa` или `BuildArtifact::AppBundle` | Поддержка `MODULE.bazel` и legacy `WORKSPACE`, парсинг `--show_result=10` для точного пути к `.ipa`. |

### 6.4. Контроллер headless VM: QEMU + KVM + Anathema (`src/vm/`)

```rust
// src/vm/controller.rs
use std::collections::BTreeMap;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use crate::error::KyoResult;
use crate::types::{HostPath, LogEntry, VmPath};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VmBackendKind {
    AnathemaX86_64Kvm,   // macOS 27 KDK x86_64 kernel + anathema-xboot + m27aot
    StambhaArm64e,       // Задел на будущее (пока возвращает VM_UNSUPPORTED_BACKEND)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SharedDirTransport {
    VirtioFs,            // Если гость поддерживает virtiofs kext + virtiofsd на хосте
    Plan9,               // Если гость поддерживает 9p
    SftpTarSync,         // Надёжный дефолт: инкрементальная синхронизация tar/SFTP поверх russh
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnathemaVmConfig {
    pub backend: VmBackendKind,
    pub qemu_binary: String,            // "qemu-system-x86_64" или путь к anthem-qemu
    pub uefi_firmware_path: String,     // EnvPath к OVMF / anathema-xboot.fd
    pub disk_image_path: String,        // EnvPath к macos27.qcow2
    pub efi_vars_path: Option<String>,
    pub memory_gb: u32,                 // дефолт 12 (минимум 8)
    pub cpu_cores: u32,                 // дефолт 6
    pub cpu_model: String,              // сверить с reference/anathema_notes.md
    pub ssh_host_port: u16,             // например 2222 -> guest :22
    pub ssh_user: String,
    pub ssh_key_host_path: HostPath,    // Ed25519 приватный ключ (на хосте)
    pub qmp_socket_path: String,        // /tmp/kyo-anathema-qmp.sock (внутри BuildEnvironment)
    pub shared_dir_transport: SharedDirTransport,
    pub guest_workspace_root: VmPath,   // например "/Users/builder/KyoWorkspace"
    pub vnc_port: Option<u16>,          // Только при feature = "simulator-vnc"
    pub extra_qemu_args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmLifecycleState {
    Stopped,
    ProbingKvm,
    StartingQemu { pid_or_pgid: u32 },
    WaitingForSsh { elapsed_s: u32 },
    Running { ssh_endpoint: String, uptime_s: u64 },
    Stopping,
    Failed { message: String },
}

#[derive(Debug, Clone)]
pub struct RemoteExecOutput {
    pub exit_code: i32,
    pub stdout_tail: String,
}

#[async_trait]
pub trait VmController: Send + Sync {
    async fn state(&self) -> VmLifecycleState;
    async fn probe_kvm(&self, cancel: CancellationToken) -> KyoResult<KvmProbeResult>;

    /// Запускает headless QEMU (без GUI-окна QEMU) и ждёт готовности SSH.
    async fn ensure_running(
        &self,
        log_tx: flume::Sender<LogEntry>,
        state_tx: flume::Sender<VmLifecycleState>,
        cancel: CancellationToken,
    ) -> KyoResult<()>;

    /// Корректное выключение: QMP `system_powerdown` (20с) -> QMP `quit` (5с) -> kill PGID.
    async fn stop_graceful(
        &self,
        state_tx: flume::Sender<VmLifecycleState>,
    ) -> KyoResult<()>;

    /// Синхронизация проекта хоста -> guest_workspace_root (zero-copy при VirtioFs/Plan9, tar/SFTP при SftpTarSync).
    async fn sync_project_to_guest(
        &self,
        project_host_dir: &HostPath,
        project_name: &str,
        cancel: CancellationToken,
    ) -> KyoResult<VmPath>;

    /// Выполнение команды в гостевой macOS через постоянную SSH-сессию russh со стримингом строк.
    async fn exec_streaming(
        &self,
        cmd: &str,
        cwd: Option<&VmPath>,
        env: &BTreeMap<String, String>,
        log_tx: flume::Sender<LogEntry>,
        cancel: CancellationToken,
    ) -> KyoResult<RemoteExecOutput>;

    /// Забор собранного .app/.ipa с гостевой macOS на хост.
    async fn pull_artifact(
        &self,
        guest_path: &VmPath,
        host_dest: &HostPath,
        cancel: CancellationToken,
    ) -> KyoResult<()>;
}
```

**Правила запуска QEMU для headless-режима (`qemu_controller.rs`):**
- Обязательные базовые аргументы: `-enable-kvm -display none -serial stdio -qmp unix:<qmp_sock>,server,nowait -m <mem>G -smp <cores> -nic user,model=virtio-net-pci,hostfwd=tcp:0.0.0.0:<ssh_port>-:22` (на Linux предпочтительно `127.0.0.1:<ssh_port>-:22`; на Windows внутри WSL2 допускается `127.0.0.1` при `localhostForwarding=true` либо fallback на `wsl_ip:<ssh_port>` — выбор адреса инкапсулируется в `resolve_ssh_endpoint()`).
- **KVM-проверка (`kvm_probe.rs`):** проверяет `/dev/kvm` на существование и R/W права внутри `BuildEnvironment` (на Linux напрямую, на Windows через `wsl.exe`). При отсутствии `/dev/kvm` немедленно возвращает `KyoError::Vm { code: "VM_NO_KVM", ... }` с точной подсказкой.
- **Скрин/Симулятор (опционально):** под `#[cfg(feature = "simulator-vnc")]` добавляется `-vnc 127.0.0.1:<port>` (или отдельный VNC-мост к окну iOS Simulator внутри гостя), отображаемый в `src/vm/simulator_stream.rs`. Без этой фичи GPU-окно QEMU отсутствует полностью.
- **SSH (`src/vm/ssh_client.rs`):** использует `russh` `0.50.1` (ключи через `russh::keys`) и `russh-sftp`. Держит **один** переиспользуемый `client::Handle` с keepalive (`keepalive_interval = 15s`, auto-reconnect при обрыве). Проверка host key сохраняется в `known_hosts` внутри `app_config_dir` (TOFU на первом подключении с предупреждением при смене ключа).

### 6.5. Подпись, патчинг и инжект твиков (`src/signing/`)

```rust
// src/signing/engine.rs
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;
use crate::error::KyoResult;
use crate::types::{CertId, HostPath, ProfileId};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SigningIdentity {
    pub id: CertId,
    pub display_name: String,
    pub p12_path: HostPath,
    pub team_id: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    // ПАРОЛЬ НИКОГДА НЕ ХРАНИТСЯ ЗДЕСЬ — только в SecretStore по ключу cert:<id>!
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvisioningProfileInfo {
    pub id: ProfileId,
    pub path: HostPath,
    pub name: String,
    pub uuid: String,
    pub team_id: String,
    pub app_id_pattern: String,         // например "ABCDE12345.com.example.*"
    pub is_wildcard: bool,
    pub expires_at: DateTime<Utc>,
    pub provisioned_udids: Vec<String>,
    pub has_get_task_allow: bool,
    pub entitlements_xml: String,
}

#[derive(Debug, Clone)]
pub struct DylibInjection {
    pub dylib_path: HostPath,
    pub weak_load: bool,                // true -> LC_LOAD_WEAK_DYLIB (-w)
    pub target_name: Option<String>,    // имя файла внутри .app / Frameworks
}

#[derive(Debug, Clone, Default)]
pub struct PatchOptions {
    pub bundle_id: Option<String>,      // -b
    pub display_name: Option<String>,   // -n
    pub bundle_version: Option<String>, // -r
    pub custom_entitlements: Option<HostPath>, // -e
    pub inject_dylibs: Vec<DylibInjection>,    // -l (и -w при weak_load)
    pub zip_level: u8,                  // 0..=9 (дефолт 1 для скорости dev-сборки)
    pub force_resign: bool,             // -f
}

#[derive(Debug, Clone)]
pub struct SignedArtifact {
    pub ipa_path: HostPath,
    pub effective_bundle_id: String,
    pub effective_display_name: String,
    pub injected_dylibs: Vec<String>,
}

#[async_trait]
pub trait SigningEngine: Send + Sync {
    /// Парсит CMS-обёртку .mobileprovision (поиск <?xml.. </plist> границ) и извлекает метаданные через крейт `plist`.
    async fn inspect_profile(&self, path: &HostPath) -> KyoResult<ProvisioningProfileInfo>;

    /// Проверяет валидность пары (сертификат + пароль из SecretStore + профиль + целевой UDID).
    async fn validate_signing_pair(
        &self,
        identity: &SigningIdentity,
        p12_password: &Zeroizing<String>,
        profile: &ProvisioningProfileInfo,
        target_udid: Option<&str>,
    ) -> KyoResult<Vec<String>>; // список warning'ов (например скорое истечение)

    /// Выполняет патч Info.plist (при необходимости), инжект .dylib и переподпись через нативный zsign/zsign.exe.
    /// На Windows ВСЕГДА работает нативно на хосте (НЕ через WSL2!).
    async fn sign_and_patch(
        &self,
        input_path: &HostPath,          // .ipa или .app директория
        output_ipa: &HostPath,
        identity: &SigningIdentity,
        p12_password: &Zeroizing<String>,
        profile: &ProvisioningProfileInfo,
        options: &PatchOptions,
        cancel: CancellationToken,
    ) -> KyoResult<SignedArtifact>;
}
```

**Правила `ZsignEngine` (`src/signing/zsign_engine.rs`):**
- Перед вызовом `zsign` проверяет наличие бинарника (из `AppConfig.zsign_path` или `which("zsign")` / `zsign.exe` рядом с бинарником IDE).
- Собирает аргументы (сверяя с `reference/zsign_help.txt`):
  `-k <p12> -p <password> -m <mobileprovision> -z <zip_level> -o <output_ipa>` + опционально `-b`, `-n`, `-r`, `-e`, `-f`.
- **Пометка секрета:** индекс значения после `-p` добавляется в `secret_arg_indices`, чтобы логгер **никогда** не вывел пароль.
- **Инжект нескольких `.dylib`:** если `options.inject_dylibs.len() == 1`, передаёт `-l <dylib>` (и `-w` при `weak_load`). Если несколько `.dylib` или `dylib_name_override.is_some()` — безопасно распаковывает `.ipa` через `IpaArchive` (с проверкой zip-slip!), копирует файлы в `Payload/<App>.app/Frameworks/`, вызывает `zsign` на распакованной `.app` директории со строками `-l @executable_path/Frameworks/<name>` (проверив поддержку нескольких `-l` в локальном `zsign`; при отсутствии — последовательный патчинг бинарника, затем финальная подпись).
- **Безопасность `plist_patcher.rs`:** `Info.plist` внутри `.ipa` читается через крейт `plist` (никаких shell-вызовов `plutil`), чтобы точно определить `effective_bundle_id` и `effective_display_name` для последующего запуска приложения через `idevice`.
- **Важно по безопасности `-p`:** в `/proc/<pid>/cmdline` (Linux) и в WMI command line (Windows) аргумент `-p` временно виден локальным процессам пользователя. Это явно фиксируется как security debt с путём устранения — переход на C++ FFI-обёртку над `libzsign` в v2 (см. раздел 8).

### 6.6. Нативный iOS-слой без Python (`src/device/`)

```rust
// src/device/manager.rs
use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use crate::error::KyoResult;
use crate::types::{DeviceId, HostPath, LogEntry};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionKind {
    Usb,
    Network,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub udid: DeviceId,
    pub name: String,
    pub product_type: String,           // например "iPhone16,1"
    pub ios_version: semver::Version,   // например 18.2.0 или 17.5.0
    pub connection: ConnectionKind,
    pub paired: bool,
    pub developer_mode_enabled: Option<bool>,
    pub requires_remote_xpc_tunnel: bool, // true для ios_version.major >= 17
}

#[derive(Debug, Clone)]
pub enum DeviceWatchEvent {
    Attached(DeviceInfo),
    Detached(DeviceId),
    Updated(DeviceInfo),
    MuxUnavailable { reason: String },
}

#[derive(Debug, Clone)]
pub struct InstallProgress {
    pub percent: u8,                    // 0..=100
    pub status: String,                 // "Uploading", "VerifyingApplication", "Complete"
}

pub struct PortForwardHandle {
    pub local_port: u16,
    pub device_port: u16,
    pub cancel: CancellationToken,
}

#[async_trait]
pub trait DeviceManager: Send + Sync {
    /// Запускает фоновый слушатель usbmuxd hot-plug (авто-реконнект с backoff 1s..10s).
    /// На Linux: /var/run/usbmuxd; на Windows: TCP 127.0.0.1:27015 (Apple Mobile Device Service).
    async fn watch_devices(
        &self,
        event_tx: flume::Sender<DeviceWatchEvent>,
        cancel: CancellationToken,
    ) -> KyoResult<()>;

    async fn list_devices(&self, cancel: CancellationToken) -> KyoResult<Vec<DeviceInfo>>;

    /// Для iOS 17+: поднимает и кеширует туннель CoreDeviceProxy -> RSD/RemoteXPC.
    /// Для iOS <= 16: no-op (работает через lockdownd).
    async fn ensure_tunnel(&self, udid: &DeviceId, cancel: CancellationToken) -> KyoResult<()>;

    /// Устанавливает подписанный .ipa через InstallationProxyClient с прогрессом.
    async fn install_ipa(
        &self,
        udid: &DeviceId,
        ipa_path: &HostPath,
        progress_tx: flume::Sender<InstallProgress>,
        cancel: CancellationToken,
    ) -> KyoResult<()>;

    /// Запускает установленное приложение (для iOS 17+ через RemoteXPC/DVT/CoreDevice,
    /// для iOS <= 16 через lockdownd/debugserver).
    async fn launch_app(
        &self,
        udid: &DeviceId,
        bundle_id: &str,
        env: &[(String, String)],
        cancel: CancellationToken,
    ) -> KyoResult<Option<u32>>; // опциональный PID

    /// Стримит системные логи устройства через SyslogRelayClient (с фильтрацией по process/bundle).
    async fn stream_syslog(
        &self,
        udid: &DeviceId,
        filter_process: Option<String>,
        log_tx: flume::Sender<LogEntry>,
        cancel: CancellationToken,
    ) -> KyoResult<()>;

    /// Пробрасывает локальный TCP-порт на порт устройства (например SSH :22 для джейлбрейка или debugserver).
    async fn forward_port(
        &self,
        udid: &DeviceId,
        device_port: u16,
        preferred_local_port: Option<u16>,
    ) -> KyoResult<PortForwardHandle>;
}
```

**Детали реализации `IdeviceManager` (`src/device/idevice_manager.rs`):**
- Использует **`idevice`** (`UsbmuxdConnection`, `InstallationProxyClient`, `SyslogRelayClient`, `CoreDeviceProxy`, `RsdHandshake`) — **никакого Python / `libimobiledevice` CLI**.
- `ensure_tunnel` хранит активные `TunnelSession` в `tokio::sync::RwLock<HashMap<DeviceId, Arc<TunnelSession>>>` (это I/O-кеш сервиса, **не** UI-состояние!). При `DeviceWatchEvent::Detached` соответствующая сессия закрывается и удаляется.
- `SshDebDeployer` (`src/device/deb_deployer.rs`) для `TheosDeployMode::JailbrokenDeb`: использует `PortForwardHandle` (порт `22` на iPhone по USB, либо прямой Wi-Fi адрес из настроек проекта) + `russh` + `russh-sftp` для загрузки `.deb` в `/tmp/`, затем выполняет `dpkg -i /tmp/<pkg>.deb` и опционально `sbreload`.

### 6.7. LSP-клиент для `sourcekit-lsp` (`src/lsp/`)

```rust
// src/lsp/client.rs
use async_trait::async_trait;
use lsp_types::{
    CompletionItem, Hover, Location, Position, Range, TextDocumentContentChangeEvent,
};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use crate::error::KyoResult;
use crate::types::HostPath;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionEncoding {
    Utf16,
    Utf8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LspStatus {
    Stopped,
    Starting,
    Ready,
    Crashed { restarts: u32, last_error: Option<&'static str> },
    Unavailable, // sourcekit-lsp не найден в BuildEnvironment
}

#[derive(Debug, Clone)]
pub struct UiDiagnostic {
    pub path: HostPath,
    pub range: Range,                   // в LSP-координатах (UTF-16/UTF-8, пересчитанных в host)
    pub severity: lsp_types::DiagnosticSeverity,
    pub source: Option<String>,
    pub code: Option<String>,
    pub message: String,
    pub suppressed_by_logos: bool,
}

#[derive(Debug, Clone)]
pub enum LspNotification {
    StatusChanged(LspStatus),
    Diagnostics { path: HostPath, items: Vec<UiDiagnostic> },
}

#[async_trait]
pub trait LspClient: Send + Sync {
    fn position_encoding(&self) -> PositionEncoding;
    async fn start(
        &self,
        workspace_root: &HostPath,
        notify_tx: flume::Sender<LspNotification>,
        cancel: CancellationToken,
    ) -> KyoResult<()>;
    async fn did_open(&self, path: &HostPath, language_id: &str, version: i32, text: String) -> KyoResult<()>;
    async fn did_change(&self, path: &HostPath, version: i32, changes: Vec<TextDocumentContentChangeEvent>) -> KyoResult<()>;
    async fn did_save(&self, path: &HostPath) -> KyoResult<()>;
    async fn did_close(&self, path: &HostPath) -> KyoResult<()>;
    async fn completion(&self, path: &HostPath, pos: Position) -> KyoResult<Vec<CompletionItem>>;
    async fn hover(&self, path: &HostPath, pos: Position) -> KyoResult<Option<Hover>>;
    async fn goto_definition(&self, path: &HostPath, pos: Position) -> KyoResult<Vec<Location>>;
    async fn shutdown(&self) -> KyoResult<()>;
}
```

**Критические детали `SourceKitLspClient` (`src/lsp/transport.rs`, `src/lsp/coordinator.rs`):**
- Запускает `sourcekit-lsp` через `BuildEnvironment::spawn_streaming` (на Windows автоматически внутри WSL2 с `Swift Linux SDK`, на Linux — нативно!).
- Фрейминг строго по стандарту LSP Base Protocol: заголовки `Content-Length: <N>\r\n\r\n<JSON>`.
- **Обязательная трансляция URI:** все исходящие `textDocument.uri` и `rootUri` проходят через `PathTranslator::host_uri_to_env_uri` (`file:///C:/...` -> `file:///mnt/c/...`). Все входящие `publishDiagnostics.uri` и `Location.uri` проходят обратно через `env_uri_to_host_uri`.
- **Инкрементальная синхронизация:** запрашивает `TextDocumentSyncKind::INCREMENTAL` (при отказе сервера — fallback на `FULL`).
- **Auto-restart:** при неожиданном падении `sourcekit-lsp` выполняется до `3` перезапусков с exponential backoff (`1s`, `3s`, `8s`) и повторной отправкой `didOpen` для всех открытых вкладок.

### 6.8. Конфигурация и безопасное хранилище (`src/config/`)

```rust
// src/config/secrets.rs
use zeroize::Zeroizing;
use crate::error::KyoResult;

/// Абстракция системного хранилища секретов:
/// Linux -> Secret Service (D-Bus / GNOME Keyring / KWallet)
/// Windows -> Windows Credential Manager
pub trait SecretStore: Send + Sync {
    fn set_secret(&self, key: &str, value: &Zeroizing<String>) -> KyoResult<()>;
    fn get_secret(&self, key: &str) -> KyoResult<Option<Zeroizing<String>>>;
    fn delete_secret(&self, key: &str) -> KyoResult<()>;
}

pub struct KeyringSecretStore {
    pub service_name: String, // "com.kyoide.desktop"
}
```

```rust
// src/config/models.rs
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub schema_version: u32,            // 1
    pub theme: String,                  // "kyo-dark"
    pub editor_font_family: String,
    pub editor_font_size: f32,          // дефолт 13.5
    pub tab_size: u8,                   // дефолт 4
    pub zsign_path: Option<HostPath>,
    pub wsl_distro_name: String,        // дефолт "KyoLinux"
    pub wsl_rootfs_dir: Option<HostPath>,
    pub xtool_binary: Option<String>,
    pub theos_path: Option<String>,     // EnvPath внутри окружения
    pub bazel_binary: Option<String>,
    pub sourcekit_lsp_binary: Option<String>,
    pub vm: Option<AnathemaVmConfig>,
    pub identities: Vec<SigningIdentity>,
    pub profiles: Vec<ProvisioningProfileInfo>,
    pub recent_projects: Vec<HostPath>,
}
```

**Расположение файлов (`directories::ProjectDirs::from("com", "kyoide", "KyoIDE")`):**
- `config.toml` — глобальные настройки (атомарная запись: `config.toml.tmp` -> `sync_all()` -> `rename`).
- `known_hosts` — SSH-ключи гостей Anathema VM.
- `<project>/.kyoide/project.toml` — активный `BuildProfile`, выбранный `CertId`/`ProfileId`, `TheosDeployMode`, `bundle_id_override`, `display_name_override`, аргументы сборки.

---

## 7. Пошаговые Data Flow пайплайны (End-to-End)

### 7.1. Сценарий 1: `Run (xtool / Theos / Anathema VM / Bazel) -> zsign -> idevice -> Syslog`

```mermaid
sequenceDiagram
    actor User
    participant UI as WorkspaceView / Toolbar (GPUI)
    participant Orch as BuildOrchestrator (Tokio)
    participant Env as BuildEnvironment / VmController
    participant Sign as ZsignEngine (Host)
    participant Dev as IdeviceManager (Host)
    participant iOS as iPhone (USB/Wi-Fi)

    User->>UI: Клик "Run" (Ctrl+R)
    UI->>Orch: run_pipeline(BuildRequest, device_id, cert_id, profile_id, cancel_token)
    Orch-->>UI: UiEvent::BuildStateChanged(CheckingEnvironment)
    Orch->>Env: check_ready() (+ ensure_running() для AnathemaVm)
    Orch-->>UI: BuildStateChanged(Compiling)
    Orch->>Env: spawn_streaming / exec_streaming
    loop Каждые 24 мс (батч <= 512 строк)
        Env-->>Orch: stdout/stderr -> LogBatcher + DiagnosticParser
        Orch-->>UI: UiEvent::BuildLogBatch + LspDiagnosticsUpdated
    end
    Env-->>Orch: BuildArtifact (.ipa | .app | .dylib | .deb)

    alt BuildArtifact::Deb (Theos Jailbroken)
        Orch->>Dev: forward_port(udid, 22)
        Dev-->>Orch: PortForwardHandle(local_port)
        Orch->>iOS: SshDebDeployer (SFTP upload -> dpkg -i -> sbreload)
    else BuildArtifact::Ipa | AppBundle | Dylib (Sideload)
        Orch-->>UI: BuildStateChanged(Signing / InjectingTweak)
        Orch->>Sign: get_secret(cert:<id>) -> Zeroizing<String>
        Orch->>Sign: sign_and_patch(artifact, output_ipa, identity, pwd, profile, patch_opts)
        Sign-->>Orch: SignedArtifact { ipa_path, effective_bundle_id }
        Orch-->>UI: BuildStateChanged(Deploying)
        opt iOS >= 17
            Orch->>Dev: ensure_tunnel(udid) (CoreDeviceProxy + RsdHandshake)
        end
        Orch->>Dev: install_ipa(udid, ipa_path, progress_tx)
        Dev->>iOS: InstallationProxyClient upload & install
        Orch-->>UI: BuildStateChanged(Launching)
        Orch->>Dev: launch_app(udid, effective_bundle_id)
        Dev->>iOS: RemoteXPC / DVT launch
        Orch-->>UI: BuildStateChanged(Succeeded)
        Dev-->>UI: SyslogRelayClient -> LogBatcher -> UiEvent::SyslogBatch
    end
```

**Ключевые переходы ошибок:**
- Любой отказ на шаге `Compiling` сохраняет структурированные `ParsedCompilerDiagnostic` и автоматически открывает вкладку `Problems` / `Build Log`.
- Отмена (`Stop` / `Ctrl+.`) дёргает `cancel_token.cancel()`, убивает дерево процессов (PGID / Job Object), прерывает загрузку в `InstallationProxyClient` и переводит UI в `BuildPhase::Cancelled` за `< 200 мс` (принудительно `< 2.5 с`).

### 7.2. Сценарий 2: Первый запуск на Windows (WSL2 + `.wslconfig` + USB-детект iPhone)

```mermaid
flowchart TD
    Start["Старт kyo-ide.exe на Windows 11"] --> Init["GlobalTokio::init() + AppState + открытие WorkspaceView"]
    Init --> ParallelFork{"Параллельный старт (2 независимых ветки)"}

    ParallelFork -->|Ветка A: Нативный USB/Wi-Fi на хосте| Mux["IdeviceManager::watch_devices() -> TCP 127.0.0.1:27015"]
    Mux -->|AMDS активен| DevOK["iPhone обнаружен (USB/Wi-Fi) -> DevicePicker + badge"]
    Mux -->|AMDS недоступен| DevWarn["StatusBar warning: установите Apple Devices / iTunes"]

    ParallelFork -->|Ветка B: Окружение сборки| WslInspect["WslBootstrapService::inspect('KyoLinux')"]
    WslInspect --> HasWsl{"WSL2 и дистрибутив готовы?"}
    HasWsl -->|Нет| Wizard["Открыть WslWizardModalView"]
    Wizard --> PatchCfg["Пропатчить %USERPROFILE%\\.wslconfig: nestedVirtualization=true, localhostForwarding=true"]
    PatchCfg --> Import["wsl --import KyoLinux <dir> <rootfs.tar.zst> --version 2 (проверка SHA-256)"]
    Import --> RestartWsl["wsl --shutdown (с предупреждением пользователю)"]
    RestartWsl --> ProbeKvm

    HasWsl -->|Да| CheckCfg{"nestedVirtualization=true?"}
    CheckCfg -->|Нет| PatchCfg
    CheckCfg -->|Да| ProbeKvm["probe_capabilities(): проверка /dev/kvm, xtool, theos, swift, sourcekit-lsp, qemu"]
    ProbeKvm --> Ready["WindowsWslEnvironment готов; VM доступна (has_kvm=true)"]
```

**Важно:** Ветка A (`idevice` + `zsign.exe`) работает **независимо** от готовности WSL2 — пользователь видит свой iPhone и может смотреть `syslog` / переподписывать готовые `.ipa` с первой секунды запуска даже до завершения импорта WSL2 rootfs!

### 7.3. Сценарий 3: Редактирование `.swift` или `Tweak.x` -> Rope -> Tree-sitter -> LSP -> GPUI

```mermaid
sequenceDiagram
    actor User
    participant Ed as EditorView (GPUI)
    participant Doc as DocumentState (GPUI)
    participant TS as SyntaxEngine + LogosScanner (Sync/Fast)
    participant Coord as LspCoordinator (Tokio)
    participant LSP as sourcekit-lsp (Host / WSL2)

    User->>Ed: Ввод символа / вставка через IME (EntityInputHandler)
    Ed->>Doc: apply_edit(range, text)
    Doc->>Doc: UndoStack.push_grouped() + version += 1
    Doc->>Doc: RopeBuffer.replace_byte_range() -> TextEditDelta
    Doc->>TS: update_incremental(delta, &rope) (бюджет <= 8ms)
    TS-->>Doc: Инвалидировать кэш ShapedLine затронутых строк
    Doc-->>Ed: cx.notify() -> немедленный рендер 120 FPS (без ожидания LSP!)

    Doc->>Doc: Перезапустить debounce-таймер (120 ms) для didChange
    Doc-->>Coord: send(LspCmd::DidChange { path, version, lsp_delta })
    Coord->>Coord: PathTranslator::host_uri_to_env_uri()
    Coord->>LSP: JSON-RPC textDocument/didChange (Content-Length framed)

    par Диагностика в фоне
        LSP-->>Coord: textDocument/publishDiagnostics
        Coord->>Coord: env_uri_to_host_uri() + фильтр Logos (%-директивы)
        Coord-->>Ed: UiEvent::LspDiagnosticsUpdated
        Ed->>Ed: Обновить BTreeMap<line, Vec<UiDiagnostic>> + cx.notify() (squiggles)
    and Автодополнение (по Ctrl+Space или триггеру "." / ":")
        User->>Ed: Триггер completion
        Ed->>Coord: completion(path, byte_to_lsp_pos(cursor)) (debounce 80ms)
        Coord->>LSP: JSON-RPC textDocument/completion
        LSP-->>Coord: Vec<CompletionItem>
        Coord-->>Ed: Показать AutocompletePopup (deferred overlay)
    end
```

**Критический инвариант:** Ввод символов **никогда** не ждёт ответа от `sourcekit-lsp`. Если LSP перезагружается или не установлен, редактор, `Undo/Redo`, `Tree-sitter` и `LogosScanner` продолжают работать на 120 FPS.

---

## 8. Обработка ошибок, отмена задач, процесс-деревья и безопасность

### 8.1. Иерархия отмены (`src/runtime/cancellation.rs`)

```rust
pub struct CancellationRegistry {
    app_root: CancellationToken,
    slots: parking_lot::Mutex<HashMap<TaskSlot, (TaskId, CancellationToken)>>,
    next_id: std::sync::atomic::AtomicU64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TaskSlot {
    ActiveBuild,
    ActiveDeploy,
    Syslog(DeviceId),
    VmLifecycle,
    LspServer,
    WslBootstrap,
}
```

- При старте нового `ActiveBuild` прежний токен в слоте `ActiveBuild` отменяется и заменяется дочерним `app_root.child_token()`.
- При закрытии окна отменяется `app_root`: одновременно корректно гасятся сборки, `sourcekit-lsp`, `syslog_relay`, и запускается `VmController::stop_graceful()`.

### 8.2. Гарантированное уничтожение деревьев процессов (`src/platform/process_supervisor.rs`)

| Платформа | Запуск | Мягкая остановка | Жёсткая остановка |
| :--- | :--- | :--- | :--- |
| **Linux (host)** | `pre_exec` вызывает `nix::unistd::setsid()` -> `pgid == pid`. | `killpg(Pid::from_raw(pgid), Signal::SIGTERM)`, ожидание `2.0 с`. | `killpg(Pid::from_raw(pgid), Signal::SIGKILL)`. |
| **Windows (host, `zsign.exe`, `wsl.exe`)** | `creation_flags(CREATE_NO_WINDOW)` + `CreateJobObjectW` с `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` + `AssignProcessToJobObject`. | Для WSL-команд: `wsl.exe -d <distro> -- kill -TERM -<guest_pgid>` (читается из `pgid_file`), ожидание `2.0 с`. | `kill -KILL -<guest_pgid>` + `TerminateJobObject(job, 1)`. |
| **Anathema QEMU VM** | Независимый слот `VmLifecycle` (сборка отмена != выключение VM!). | QMP `{"execute":"system_powerdown"}`, ожидание `20.0 с`. | QMP `{"execute":"quit"}` (`5.0 с`), затем kill PGID QEMU. |

> **Подводный камень:** Не убивайте только `wsl.exe` через `TerminateProcess` без сигнала PGID внутри Linux-ядра WSL2 — иначе дочерний `swiftc` или `qemu-system-x86_64` останется «зомби» внутри WSL2, потребляя RAM и удерживая `/dev/kvm`!

### 8.3. Безопасность

1. **Пароли сертификатов (`.p12`):**
   - Хранятся только в системном хранилище через `KeyringSecretStore` (ключ `"cert:<uuid>"`).
   - В памяти оборачиваются в `zeroize::Zeroizing<String>`.
   - Любая строка команды в логах проходит через `CommandSpec::redacted_display()`.
   - **Известное ограничение CLI `zsign`:** передача пароля через `-p <password>` кратковременно видна в таблице аргументов процесса (`/proc/<pid>/cmdline` / WMI). Документируется как шаг hardened-roadmap: в будущей минорной версии заменить subprocess-вызов на тонкий C++ FFI wrapper вокруг `libzsign` (`zsign_sign_in_memory`), передающий пароль без argv.
2. **Защита от Zip-Slip и Symlink Escape (`src/signing/ipa_archive.rs`, `wsl_bootstrap.rs`):**
   - При распаковке `.ipa` или `.tar` каждый путь нормализуется; отклоняются абсолютные пути, компоненты `..`, а также symlink-записи, указывающие за пределы целевого временного каталога (`KyoError::UnsafePath`).
3. **Валидация прав и путей:**
   - Временные каталоги переподписи создаются через `tempfile::TempDir` с правами `0700` на Unix и очищаются при `Drop` (даже при панике/отмене).
   - Проверка `SHA-256` перед запуском `wsl --import` для загружаемых/импортируемых rootfs-образов.
4. **SSH к Anathema VM:**
   - Аутентификация только по Ed25519 ключу (без паролей в конфиге).
   - Проверка host key (TOFU при первом подключении, жёсткая ошибка при несовпадении сохранённого ключа).
5. **Очистка диагностики и crash-логов:**
   - Никаких авто-телеметрий. Файлы логов в `<app_data>/logs/kyo-ide.log` с ежедневной ротацией и запретом записи секретов / содержимого `.mobileprovision` приватных полей.

---

## 9. Дорожная карта реализации (Phases 1–5)

> Каждый этап обязан давать **компилируемый, запускаемый и тестируемый** бинарник `cargo build && cargo test`.

### Фаза 1 — Фундамент, GPUI Shell, `TokioBridge`, `BuildEnvironment`, детект iPhone (`idevice`) и Syslog

- **Цель:** Рабочее нативное окно GPUI (toolbar, sidebar заглушка, центральная область приветствия, bottom panel с вкладкой `Syslog`), асинхронный мост `TokioBridge`, чтение/запись `config.toml`, детект подключённых iPhone через нативный `idevice` и живой батчированный стрим `syslog_relay`.
- **Создаваемые файлы:**
  - `Cargo.toml`, `build.rs`, `src/main.rs`, `src/lib.rs`, `src/error.rs`, `src/types.rs`
  - `src/app/*` (`tokio_bridge.rs`, `app_state.rs`, `actions.rs`, `keymap.rs`, `theme.rs`)
  - `src/runtime/*` (`cancellation.rs`, `log_buffer.rs`, `coalescer.rs`)
  - `src/config/*` (`models.rs`, `store.rs`, `secrets.rs`)
  - `src/platform/*` (`path_translator.rs`, `environment.rs`, `unix_env.rs`, `windows_wsl_env.rs`, `process_supervisor.rs`, `wsl_bootstrap.rs` — без UI-мастера, с unit-тестами `WslPathTranslator`)
  - `src/device/manager.rs`, `src/device/idevice_manager.rs`, `src/device/tunnel.rs` (скелет + `ensure_tunnel` для iOS 17+)
  - `src/ui/*` минимальный каркас: `workspace.rs`, `toolbar.rs`, `bottom_panel.rs`, `log_console.rs`, `device_picker.rs`, `status_bar.rs`, `toast_host.rs`
- **Нужные файлы из `reference/`:** `reference/zed_Cargo.toml`, `reference/idevice_README.md`.
- **Неизменяемые инварианты:** Контракты из разделов 4, 6.1, 6.2, 6.6, 6.8. На Windows `idevice` работает нативно на хосте.
- **Критерии приёмки:**
  - `cargo test` (unit-тесты `WslPathTranslator`, `IdentityTranslator`, `LogRingBuffer`, atomic `ConfigStore`, `CancellationRegistry`).
  - `cargo run`: открывается окно `120 FPS`, при подключении iPhone по USB он появляется в `DevicePicker`, поток `syslog_relay` не фризит UI.

### Фаза 2 — Кастомный редактор кода (`ropey` + `tree-sitter` + `Logos`), дерево проекта и `notify`

- **Цель:** Полноценный сверхбыстрый редактор с многовкладочностью, файловым деревом с `notify`, инкрементальной подсветкой `Swift`, `ObjC/C++`, `Logos`, `Starlark`, `JSON`, `TOML`, `Makefile/Shell`, IME/кириллицей, Undo/Redo, поиском/переходом по файлам (`Ctrl+P`).
- **Создаваемые файлы:**
  - `queries/**`
  - `src/project/*` (`detector.rs`, `manifest.rs`, `file_tree.rs`, `watcher.rs`)
  - `src/editor/*` (все файлы: `buffer.rs`, `selection.rs`, `history.rs`, `syntax.rs`, `logos.rs`, `lsp_sync.rs`, `state.rs`, `input_handler.rs`, `view.rs`)
  - `src/ui/sidebar_tree.rs`, `src/ui/tab_bar.rs`, `src/ui/editor_pane.rs`, `src/ui/command_palette.rs`
- **Неизменяемые инварианты:** Контракты из раздела 5; нулевой блокирующий I/O на UI-потоке; виртуализация строк в `EditorView` и `SidebarTreeView`.
- **Критерии приёмки:**
  - `cargo test`: unit-тесты `RopeBuffer` + `TextEditDelta`, UTF-16 <-> byte (включая emoji и кириллицу), `UndoStack`, `LogosScanner` (`%hook`/`%orig`/`%new`/`%end`), `ProjectDetector`.
  - Вручную: открытие большого `.swift` (5 000+ строк) и `Tweak.x`, плавная прокрутка, мгновенная подсветка, сохранение `Ctrl+S`, внешнее изменение файла подхватывается `notify`.

### Фаза 3 — Подпись `zsign`, Keyring, `XtoolBackend`, `TheosBackend` и полный цикл `Run`

- **Цель:** Сборка SwiftUI/UIKit проектов (`xtool`) и твиков (`Theos`: `.deb` на JB-девайс и `.dylib` с инжектом в `.ipa` через `zsign` на обычный iPhone), UI менеджер сертификатов/профилей, смена `Bundle ID`/`Display Name` на лету, полный пайплайн `Build -> Sign -> Deploy -> Launch -> Syslog`, отмена сборок и kill process tree.
- **Создаваемые файлы:**
  - `scripts/wsl-exec-wrapper.sh`
  - `src/signing/*` (все файлы: `engine.rs`, `zsign_engine.rs`, `ipa_archive.rs`, `plist_patcher.rs`, `provisioning.rs`)
  - `src/build/backend.rs`, `src/build/orchestrator.rs`, `src/build/diagnostic_parser.rs`, `src/build/xtool_backend.rs`, `src/build/theos_backend.rs`
  - `src/device/port_forward.rs`, `src/device/deb_deployer.rs`
  - `src/ui/signing_modal.rs`, `src/ui/diagnostics_view.rs`, `src/ui/settings_modal.rs`
- **Нужные файлы из `reference/`:** `reference/zsign_help.txt`, `reference/xtool_help.txt`.
- **Неизменяемые инварианты:** Контракты из разделов 6.3, 6.5, 6.6, 8. Пароли только в `SecretStore` + `Zeroizing<String>`. `zsign` всегда на хосте.
- **Критерии приёмки:**
  - `cargo test`: zip-slip rejection тест, `PlistPatcher` тест (смена Bundle ID/Name), `ProvisioningProfileInfo` парсер (синтетический CMS + XML plist), `DiagnosticParser` (Swift/Clang/Make), `CommandSpec::redacted_display()`.
  - Вручную: сборка тестового проекта `xtool` -> переподпись `zsign` -> установка и запуск на iPhone; отмена сборки (`Stop`) убивает компилятор без зомби-процессов.

### Фаза 4 — Встроенный LSP-клиент для `sourcekit-lsp`

- **Цель:** Реальные автодополнение, диагностика (squiggles + панель `Problems`), hover-документация, go-to-definition для Swift/ObjC/C/C++; корректная работа на Windows через трансляцию `file://` URI внутрь WSL2; авто-перезапуск при падении; фильтрация ложных ошибок `sourcekit-lsp` на `%`-строках Logos.
- **Создаваемые файлы:**
  - `src/lsp/*` (все файлы: `transport.rs`, `client.rs`, `diagnostics.rs`, `coordinator.rs`)
  - Доработка `src/editor/view.rs` (squiggles, `AutocompletePopup`, `HoverPopover`) и `src/editor/state.rs` (debounce `didChange`)
- **Неизменяемые инварианты:** Контракт из раздела 6.7; ввод текста никогда не блокируется LSP.
- **Критерии приёмки:**
  - `cargo test`: JSON-RPC `Content-Length` framing тест (фрагментированные чанки + мультибайтовый UTF-8), URI translation roundtrip (`file:///C:/...` <-> `file:///mnt/c/...`), `LogosSourceMap` фильтр диагностик.
  - Вручную: открытие `xtool` Swift-проекта, правка с синтаксической ошибкой -> красный squiggle + запись в `Problems`, клик переводит курсор; `Ctrl+Space` показывает список дополнений.

### Фаза 5 — Headless Anathema QEMU/KVM VM, `BazelBackend`, мастер WSL2 и Release Hardening

- **Цель:** Полноценный цикл `AnathemaVmBackend` (`QEMU + /dev/kvm` без GUI, QMP graceful shutdown, `russh` постоянная SSH-сессия, `SharedDirTransport` с `SftpTarSync` по умолчанию и опциональным `VirtioFs`/`Plan9`, `xcodebuild CODE_SIGNING_REQUIRED=NO` -> забор `.app` -> упаковка `.ipa` -> подпись `zsign` на хосте -> `idevice`), `BazelBackend` (локальный + remote в VM), `WslWizardModalView` на Windows, опциональный `--features simulator-vnc`, финишная оптимизация размера бинарника и RAM.
- **Создаваемые файлы:**
  - `src/vm/*` (все файлы: `controller.rs`, `kvm_probe.rs`, `qemu_controller.rs`, `qmp_client.rs`, `shared_dir.rs`, `ssh_client.rs`, `simulator_stream.rs` под `cfg(feature = "simulator-vnc")`)
  - `src/build/anathema_vm_backend.rs`, `src/build/bazel_backend.rs`
  - `src/ui/vm_panel.rs`, `src/ui/wsl_wizard_modal.rs`
- **Нужные файлы из `reference/`:** `reference/anathema_notes.md`.
- **Неизменяемые инварианты:** Контракт из раздела 6.4; отсутствие `/dev/kvm` или `nestedVirtualization` даёт понятную ошибку и кнопку открытия `WslWizardModalView`.
- **Критерии приёмки:**
  - `cargo test`: `QmpClient` mock-сокет тест, `kvm_probe` парсер ошибок, `.wslconfig` идиоматичный patch-тест (сохранение чужих секций/ключей), `IpaArchive` упаковка `.app` -> `.ipa`, `BazelBackend` парсер артефактов.
  - `cargo build --release`: бинарник в бюджете `~30–50 МБ` (проверить `ls -lh target/release/kyo-ide`), простой RAM `~60–100 МБ`, `cargo clippy --all-targets -- -D warnings` чист.
  - `cargo check --features simulator-vnc` (проверка feature-гейта).

---

## 10. Жёсткие правила генерации кода для DeepSeek-V4.1-Flash-1214

1. **Строго одна фаза за промпт.** Не создавать заглушки файлов из следующих фаз без необходимости для компиляции (допускается только минимальный `NoopVmController` в Фазе 1/3, реализующий трейт `VmController` для `BuildOrchestrator`).
2. **Не менять контракты.** Трейты, структуры и имена методов из раздела 6 запрещено переименовывать или «упрощать».
3. **Запрет паник в продакшн-коде.** Избегать `.unwrap()` / `.expect()` вне тестов и единственной инициализации `GlobalTokio` / `Application::run`. Все ошибки пробрасываются через `KyoError` / `KyoResult<T>`.
4. **Никакого `Arc<Mutex<UI>>`.** Состояние UI живёт только в `Entity<T>` на потоке GPUI; межпоточное общение — через `flume` и `GlobalTokio`.
5. **Никаких блокирующих вызовов в UI-потоке.** `std::fs`, `std::process::Command`, `std::thread::sleep` внутри `Render::render` и обработчиков кликов запрещены.
6. **Не смешивать домены путей.** Функции `platform`, `build`, `lsp`, `vm`, `signing` принимают строго `HostPath`, `EnvPath` или `VmPath` — никогда сырые `String` для путей.
7. **Не добавлять сторонние крейты сверх раздела 3** (особенно `reqwest`, `openssl`, `russh-keys`, `serde_yaml`, `pyO3`, `tauri`, `egui`). Любое добавление зависимости требует явного согласования.
8. **Не использовать `format!` для сборки shell-команд с пользовательскими путями или именами.** Всегда использовать `Command::args(...)` (кроме экранированной через POSIX single-quote утилиты `shell_quote()` для удалённого SSH `exec`).
9. **Кроссплатформенная компиляция.** Весь `#[cfg(unix)]` и `#[cfg(windows)]` код должен быть изолирован в `src/platform/` и `src/config/secrets.rs` (минимальные точечные блоки). Не ломать `cargo check --target x86_64-pc-windows-gnu` / `x86_64-unknown-linux-gnu`.
10. **После каждой фазы:** обязательно запускать `cargo fmt --check`, `cargo test` и `cargo clippy --all-targets`. Исправлять предупреждения до перехода к следующей фазе.
