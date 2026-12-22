# Порт виджета на нативный Rust (Win32)

Единый документ состояния работ. При потере контекста достаточно прочитать этот
файл и `PORT-SPEC.md`.

## Цель

Убрать Electron из рантайма полностью: виджет, окно текста песни, меню и трей
становятся нативными Win32 layered-окнами. Backend (CDP, REST API, SMTC, текст
песни, агрегация состояния) уже переписан на Rust и переиспользуется как есть.

## Что уже готово

- `src/bin/ym-clock.rs` — нативные часы (`ym-clock.exe`), внедрены в сборку.
- Backend-модули (порт Electron-логики):
  - `src/api.rs` — REST API Яндекс Музыки (метаданные, лайки, поиск);
  - `src/cdp.rs` — CDP к десктоп-приложению Яндекс Музыки;
  - `src/engine.rs` — агрегация CDP + SMTC + API, события `UiEv` для UI;
  - `src/lyrics.rs` — текст песни (Яндекс, lrclib.net, кэш);
  - `src/smtc.rs` — Windows SMTC watcher;
  - `src/state.rs` — типы, настройки, логирование;
  - `src/win.rs` — Win32 FFI: layered-окна, меню, трей, single instance,
    foreground watcher, work areas, DPI.

## Архитектура

- `src/main.rs` — точка входа `ym-widget.exe` (нативный UI).
- `src/paint.rs` — общие примитивы рендера: RGBA-backbuffer, rounded rect,
  текст (DirectWrite: шейпинг через `IDWriteTextLayout::Draw` + собственный
  `IDWriteTextRenderer`, растеризация через `IDWriteGlyphRunAnalysis` так же,
  как в Chromium на Windows: ClearType 3x1 `NATURAL` с grid-fit до 20ppem /
  `NATURAL_SYMMETRIC` выше, усреднение `(r+g+b)/3` в A8-маску, затем
  Skia-совместимая mask-gamma LUT по цвету текста в `blend_mask` — sRGB-кривая
  + контраст 0.5, 3-битная таблица по зелёному каналу, как
  `SkTMaskGamma<3,3,2>`/`SkScalerContext_DW::RGBToA8`; тень использует сырую
  маску без LUT), тень, композиция изображений, `UpdateLayeredWindow`.
- `src/ui_widget.rs` — окно виджета: рендер, hit-testing, drag, ресайз за края
  и углы (min 300×96 DIP), кнопки, контекстное меню, трей. `WM_COMMAND`
  с ID команд обрабатывается как программный интерфейс (как и пункты меню).
- `src/ui_lyrics.rs` — окно текста песни: рендер строк/сообщений/спиннера,
  синхронный скролл с follow и ручным режимом, скроллбар, drag, ресайз за края
  и углы (min 280×220 DIP при `!lyricsUi.locked`), прозрачность/лок/автоскрытие.
- `src/auth.rs` — логин/токен (если нужен отдельный UI).
- `src/bin/ym-clock.rs` — часы; после рефакторинга использует `paint.rs`.
- Настройки — те же файлы в `%APPDATA%\yandex-music-widget`:
  `window.json`, `ui.json`, `lyrics-ui.json`, `lyrics-window.json`,
  `token.json`, `clock.json`, `clock-ui.json`.
- Зависимости без Electron: `ureq`, `tungstenite`, `serde`, `chrono`, `image`,
  `windows` (features: `implement`, `Foundation`, `Media_Control`,
  `Win32_*` включая `Win32_Graphics_DirectWrite` и `Win32_Graphics_Gdi`).
  eframe удалён (не использовался). Бинарники зависят только от системных DLL
  (`dwrite.dll`, `gdi32`, `user32`, `shell32`, `ole32`, `crypt32`, `ws2_32`,
  `msvcrt`, `api-ms-win-core-*`) — проверено `objdump -p`.

## Фазы

- [x] Ф0. Backend и нативные часы.
- [x] Ф1. Каркас виджета: layered-окно, позиция/лок/прозрачность, single
      instance, трей, контекстное меню.
- [x] Ф2. Рендер виджета: фон, обложка, заголовок/артист, прогресс и время;
      обновление по `UiEv::State`; текст через DirectWrite.
- [x] Ф3. Взаимодействие: play/pause, prev/next, like/dislike, seek, hover,
      drag, ресайз, действия меню.
- [x] Ф4. Окно текста: layered, лок/прозрачность, синхронный скролл,
      ручной режим, автоскрытие, «нет текста».
- [x] Ф5. Логин/ошибки/настройки: токен (DPAPI), `ApiDead`, fallback на SMTC,
      пункты меню входа/логаута. Проверено в изолированном `APPDATA`:
      без токена (SMTC-фолбэк), диалог входа (ошибка на пустой ввод, разбор
      URL с `access_token`, сохранение DPAPI), фейковый токен → 401 → `ApiDead`
      в логе, логаут удаляет `token.json`. Реальный токен не трогали.
- [x] Ф6. Сборка: `build.ps1` собирает нативную портативную папку
      `build\YMMusicWidget` — плоскую: `YMMusicWidget.exe`, `YMClock.exe`,
      `icon.ico`, `clock.ico`, `Автозапуск.vbs` (переключатель автозапуска
      виджета и часов, `HKCU\...\Run`); Electron и Node в рантайме не
      участвуют. rcedit (`tools\rcedit-x64.exe`): иконки + версия 2.0.0.0
      (обязательно `--set-file-version/--set-product-version`, иначе rcedit
      молча не создаёт version resource). Fallback на готовые exe из корня,
      если cargo/компилятора нет. Zip ≈1.6 МБ. Проверено: запуск из собранной
      папки, чистый `APPDATA` (дефолтные настройки, без токена),
      `start.ps1` переведён на нативные exe, README обновлён.
- [ ] Ф7. Полировка: регресс-проверка, DPI/мультимонитор.
      Сделано: ресайз окна текста (min 280×220 DIP, якорь противоположного
      края, сохраняется в `lyrics-window.json`); замер памяти/CPU нативной
      сборки: виджет ~27 МБ WS / 5.6 МБ private, часы ~15 МБ WS / 2.6 МБ
      private, CPU в покое 0%.
      Сделано (шрифт): рендер текста приведён к Chromium/Electron (см.
      `paint.rs`), вес заголовка виджета и «жирных» строк окна текста — 700
      (в целевом Electron CSS `font-weight: 600` рисовался bold-начертанием,
      эталон `shot_orig.png`); сверка с `capturePage()` Electron 33 по
      заголовку/артисту/тени — совпадение по пикселям (ink 218 против 212–219,
      ширина 45 против 44–46 px).
      TODO: per-monitor DPI v2 (сейчас `SetProcessDPIAware` + системный
      масштаб из `GetDeviceCaps`, WM_DPICHANGED не обрабатывается — на
      мониторах с разным масштабом окна не пересчитывают шрифты/лейаут);
      проверить на мультимониторе (здесь один экран 2560×1080 @ 96 DPI);
      полный регресс-прогон всех пунктов меню и окна текста.

## Правила экономии контекста

1. `PORT.md` — единственный источник правды; после каждого шага обновлять
   статус и журнал.
2. Большие исходники (JS, `ym-clock.rs`) читать через grep/offset, не целиком.
3. Спецификация поведения из Electron-исходников извлекается отдельным
   субагентом в `PORT-SPEC.md`.
4. Изолированные модули пишутся субагентами по точному ТЗ; основной контекст —
   только интеграция, ревью и проверка.
5. Одна фаза = сборка + проверка (лог/скрин/процессы) + запись в журнал.
6. Electron-сборка удалена из рабочей копии (остаётся в истории git);
   fallback сборки — готовые `ym-widget.exe` / `ym-clock.exe` в корне.
7. Коммиты и пуш — только по отдельной просьбе.

## Сборка и проверка

```powershell
$bin = "C:\Users\dimit\AppData\Local\Temp\opencode\w64devkit\w64devkit\bin"
$env:Path = "$bin;$env:USERPROFILE\.cargo\bin;$env:Path"
$env:CC = "$bin\gcc.exe"; $env:AR = "$bin\ar.exe"
Set-Location D:\dev\Ai\widget-music\native\gui
cargo build --release --bin ym-widget
cargo build --release --bin ym-clock
```

Проверка: запустить `target\release\ym-widget.exe`, снять скриншот области
окна, проверить процессы и `widget.log`. Настройки — в
`%APPDATA%\yandex-music-widget`.

## Журнал

- 2026-12-17: создан план; backend и часы отмечены готовыми; запущены
  извлечение спецификации и вынос примитивов рендера в `paint.rs`.
- 2026-12-20: нативный виджет и окно текста собраны и проверены вживую;
  тёмное меню (`enable_dark_menus`), исправление topmost при холодном старте,
  ресайз плашки (min 300×96 DIP, якорь противоположного края), `WM_COMMAND`
  для программного вызова команд.
- 2026-12-20: текст переведён с GDI `DrawTextW` (weight 600 падал в Bold,
  «жирный/блочный» вид) на DirectWrite: `CreateTextFormat` с реальными весами
  Segoe UI Semibold (600), шейпинг через `CreateTextLayout` + кастомный
  `IDWriteTextRenderer`, растеризация `CreateGlyphRunAnalysis` с grayscale-AA
  и `DWRITE_TEXTURE_ALIASED_1x1` (учитывать: `GetAlphaTextureBounds` для
  ClearType-текстуры пуст, поэтому берём ALIASED; координаты bounds уже
  включают baseline origin и не требуют повторного прибавления). Проверено:
  заголовок/артист/время, иконки кнопок при ширине 470 DIP, окно текста
  (онлайн-поиск при `noText: search`). Конфиги пользователя восстановлены
  (`ui.json`: buttons=false, opacity=25, locked=true, display=top;
  `window.json`: 2195,196,300×96; `lyrics-ui.json`: opacity=25, locked=true,
  noText=hide). Сборка `--bins` проходит (только 2 старых warning в `win.rs`).
- 2026-12-21: ресайз окна текста (края 4 DIP, углы 12 DIP, min 280×220 DIP,
  якорь противоположного края, сохранение в `lyrics-window.json`); в плашке
  угловая зона расширена до 12 DIP. Причина: скруглённые углы layered-окна
  имеют alpha=0 и пропускают клики, поэтому зона угла шире прямого края.
  Проверено вживую: края и углы окна текста (340×260 → 400×320 → 280×250),
  углы плашки (300×96 → 350×136 → 300×96). Конфиги восстановлены, виджет
  перезапущен, `--bins` собирается.
- 2026-12-21: Ф5 проверена в изолированном `APPDATA` (реальный токен не
  тронут): вход/логаут/401/`ApiDead`/SMTC-фолбэк. Ф6: `build.ps1` переписан
  на нативную сборку, eframe удалён из `Cargo.toml`, `start.ps1` запускает
  нативные exe, README обновлён. Сборка: `build\YMMusicWidget` (zip 1.6 МБ),
  exe с иконками и версией 0.2.0.0, запуск через `Виджет и часы.vbs` и с
  чистым `APPDATA` проверен. Electron-исходники в репо оставлены как legacy
  (в сборку не входят).
- 2026-12-22: шрифт. Причина отличия от Electron: Chromium рендерит текст
  ClearType-маской 3x1 (`DWRITE_TEXT_ANTIALIAS_MODE_CLEARTYPE`, `NATURAL` +
  grid-fit, measuring `NATURAL`), усредняет `(r+g+b)/3` в A8 и прогоняет через
  Skia preblend LUT (sRGB-энкод покрытия + контраст 0.5) — отсюда чёткость и
  «жирность». Реализовано в `paint.rs` (`rasterize_runs` + `mask_lut_for` в
  `blend_mask`, тень без LUT). Временные env-хуки (`YM_RMODE/YM_MMODE/YM_GAMMA/
  YM_TITLE_WEIGHT/YM_TEST_*/YM_DUMP`) удалены. Заголовок виджета и bold-строки
  окна текста — вес 700. Пересобрано: `cargo build --release --bins`,
  `build.ps1 -Zip` (zip 1 623 575 байт, 10 записей, версия 0.2.0.0), запуск
  через `Виджет и часы.vbs` — виджет, часы и окно текста проверены вживую.
- 2026-12-22: уборка. Готовая портативная сборка перенесена в
  `D:\programms\YMMusicWidget`, zip — в `D:\programms\YMMusicWidget-portable.zip`;
  старые клоны `D:\programms\yandex-music-widget*` удалены. Из репозитория
  удалены Electron-исходники, `node_modules`, `vendor`, `ym-native.exe`,
  старый скелет `native\{Cargo.toml,Cargo.lock,src,target}` и `native\gui\target`;
  `rcedit-x64.exe` перенесён в `tools\` (npm больше не нужен). Из
  `%APPDATA%\yandex-music-widget` удалены кэши Chromium (Cache, GPUCache,
  Local Storage и т. п.), настройки и токен не тронуты. Пути автозапуска в
  `HKCU\...\Run` (`YMMusicWidget`, `YMMusicWidgetClock`) переписаны на новую
  папку.
- 2026-12-22: портативная сборка уплощена: одна папка без `app\` и
  vbs-стартеров — `YMMusicWidget.exe`, `YMClock.exe`, `icon.ico`, `clock.ico`
  (нужны exe в рантайме для трея) и один `Автозапуск.vbs` (первый запуск
  добавляет виджет и часы в `HKCU\...\Run`, повторный убирает; при смене пути
  обновляет записи). Старые шаблоны (`Виджет*.vbs`, `Часы.vbs`,
  `Автозапуск виджета/часов.vbs`, `ЗАПУСК.txt`) удалены. `build.ps1` собирает
  плоскую папку, zip пересобран; установленная копия в
  `D:\programms\YMMusicWidget` и записи автозапуска обновлены.
