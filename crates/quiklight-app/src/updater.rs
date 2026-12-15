//! Самообновление приложения: проверка публичного GitHub Releases, загрузка
//! архива, проверка sha256 и подписи, подмена бандла после выхода.
//!
//! Манифест `latest.json` лежит ассетом последнего релиза и содержит только
//! строковые поля: `version`, `url`, `sha256`, `min_macos`. Разбор — через
//! `NSJSONSerialization`, сеть и распаковка — штатные утилиты macOS
//! (`curl`, `ditto`, `codesign`, `shasum`), без сетевых крейтов.
//!
//! UI получает события `UpdateEvent` в общем канале `WorkerEvent`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::SyncSender;
use std::thread;
use std::time::Duration;

use objc2::runtime::AnyObject;
use objc2_foundation::{NSData, NSDictionary, NSJSONReadingOptions, NSJSONSerialization, NSString};

use crate::engine::WorkerEvent;

/// URL манифеста последнего релиза (ассет `latest.json`).
/// Переопределяется переменной окружения `QUIKLIGHT_UPDATE_FEED` — удобно для
/// локальной проверки через `file://`.
pub const FEED_URL: &str =
    "https://github.com/antonbru/quiklight-macos/releases/latest/download/latest.json";

/// Идентификатор бандла: обновление обязано прийти с этим же `CFBundleIdentifier`.
const BUNDLE_ID: &str = "ru.quiklight.macos";

/// Описание доступного обновления (поля `latest.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateManifest {
    /// Версия релиза, например `0.2.0`.
    pub version: String,
    /// Прямая ссылка на `.zip` с `QuikLight.app`.
    pub url: String,
    /// SHA-256 архива (64 hex-символа, нижний регистр).
    pub sha256: String,
    /// Минимальная версия macOS для этого релиза (`13.0`, `14.0`, …).
    pub min_macos: Option<String>,
}

/// Событие обновления для UI.
#[derive(Debug, Clone)]
pub enum UpdateEvent {
    /// Проверка завершена: `Some` — доступна новая версия.
    CheckFinished(Result<Option<UpdateManifest>, String>),
    /// Сколько байт уже скачано.
    Progress { received: u64 },
    /// Обновление скачано, проверено и распаковано.
    Ready { version: String, staged: PathBuf },
    /// Любой этап сорвался.
    Failed(String),
}

/// Версия запущенного приложения (совпадает с `CFBundleShortVersionString`,
/// которую `build_app.sh` вписывает из `Cargo.toml`).
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Разобрать версию вида `0.2.0`, `v0.2.0`, `0.10.0-rc1` в три числа.
/// Переполнившийся компонент насыщается к `u32::MAX`, а не молча зануляется.
pub fn parse_version(version: &str) -> [u32; 3] {
    let trimmed = version.trim().trim_start_matches('v');
    let mut parts = [0u32; 3];
    for (index, raw) in trimmed.split('.').take(3).enumerate() {
        let digits: String = raw.chars().take_while(char::is_ascii_digit).collect();
        parts[index] = digits
            .parse::<u64>()
            .map(|v| v.min(u64::from(u32::MAX)) as u32)
            .unwrap_or(u32::MAX);
        if digits.is_empty() {
            parts[index] = 0;
        }
    }
    parts
}

/// Строгая нормализация версии релиза: ровно три числовых компонента
/// (допустим ведущий `v`). Всё остальное — маркеры path traversal через
/// версию (`0.3.0/../../../evil`) и прочий мусор — отклоняется.
fn normalize_version(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('v');
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let mut nums = [0u32; 3];
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        nums[i] = part.parse().ok()?;
    }
    Some(format!("{}.{}.{}", nums[0], nums[1], nums[2]))
}

/// Нормализация версий вида `13.0` / `14.1.2`: 1–3 числовых компонента.
fn normalize_dotted(raw: &str) -> Option<String> {
    let parts: Vec<&str> = raw.trim().split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let mut out = Vec::with_capacity(parts.len());
    for part in &parts {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        out.push(part.parse::<u32>().ok()?.to_string());
    }
    Some(out.join("."))
}

/// `remote` строго новее `local`.
pub fn is_newer(remote: &str, local: &str) -> bool {
    parse_version(remote) > parse_version(local)
}

/// URL манифеста: константа или переопределение из окружения.
pub fn feed_url() -> String {
    match std::env::var("QUIKLIGHT_UPDATE_FEED") {
        Ok(value) if !value.trim().is_empty() => value.trim().to_string(),
        _ => FEED_URL.to_string(),
    }
}

/// Разобрать и провалидировать манифест.
pub fn parse_manifest(json: &[u8]) -> Option<UpdateManifest> {
    let data = NSData::with_bytes(json);
    let object =
        NSJSONSerialization::JSONObjectWithData_options_error(&data, NSJSONReadingOptions(0))
            .ok()?;
    let dict = object.downcast::<NSDictionary>().ok()?;
    // SAFETY: JSON-объект верхнего уровня — словарь, ключи в JSON всегда строки;
    // значения остаются `AnyObject` и проверяются через `downcast_ref`.
    let dict = unsafe { dict.cast_unchecked::<NSString, AnyObject>() };

    // Версия и min_macos нормализуются строго: что сохранили, то и проверяем
    // дальше (путь каталога, сравнение с бандлом) — без рассинхрона trim/case.
    let version = normalize_version(&json_string(dict, "version")?)?;
    let url = json_string(dict, "url")?;
    let sha256 = json_string(dict, "sha256")?.trim().to_ascii_lowercase();
    let min_macos = match json_string(dict, "min_macos") {
        Some(raw) => Some(normalize_dotted(&raw)?),
        None => None,
    };
    let manifest = UpdateManifest {
        version,
        url,
        sha256,
        min_macos,
    };

    let has_scheme = ["https://", "http://", "file://"]
        .iter()
        .any(|prefix| manifest.url.starts_with(*prefix));
    if !has_scheme || manifest.url.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    if manifest.sha256.len() != 64 || !manifest.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(manifest)
}

/// Запустить проверку обновлений в фоновом потоке.
/// Ошибка запуска потока и паника внутри замыкания превращаются в
/// терминальное событие, иначе пункт меню остался бы заблокированным.
pub fn spawn_check(events: SyncSender<WorkerEvent>) {
    let err_tx = events.clone();
    let spawned = thread::Builder::new()
        .name("quiklight-update-check".into())
        .spawn(move || {
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(check)) {
                Ok(result) => result,
                Err(_) => Err("Проверка обновления завершилась неожиданно".to_string()),
            };
            let _ = events.send(WorkerEvent::Update(UpdateEvent::CheckFinished(result)));
        });
    if let Err(e) = spawned {
        let _ = err_tx.send(WorkerEvent::Update(UpdateEvent::CheckFinished(Err(
            format!("Не удалось запустить проверку обновления: {e}"),
        ))));
    }
}

/// Запустить скачивание и подготовку обновления в фоновом потоке.
pub fn spawn_download(manifest: UpdateManifest, events: SyncSender<WorkerEvent>) {
    let err_tx = events.clone();
    let spawned = thread::Builder::new()
        .name("quiklight-update-download".into())
        .spawn(move || {
            let staged = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                download_and_stage(&manifest, &events)
            }));
            let event = match staged {
                Ok(Ok(staged)) => UpdateEvent::Ready {
                    version: manifest.version.clone(),
                    staged,
                },
                Ok(Err(error)) => UpdateEvent::Failed(error),
                Err(_) => {
                    UpdateEvent::Failed("Подготовка обновления завершилась неожиданно".to_string())
                }
            };
            let _ = events.send(WorkerEvent::Update(event));
        });
    if let Err(e) = spawned {
        let _ = err_tx.send(WorkerEvent::Update(UpdateEvent::Failed(format!(
            "Не удалось запустить загрузку обновления: {e}"
        ))));
    }
}

/// Проверить манифест и сравнить версии.
fn check() -> Result<Option<UpdateManifest>, String> {
    let manifest = fetch_manifest(&feed_url())?;
    if is_newer(&manifest.version, current_version()) {
        Ok(Some(manifest))
    } else {
        Ok(None)
    }
}

fn fetch_manifest(url: &str) -> Result<UpdateManifest, String> {
    let dir = cache_dir().ok_or_else(|| "Не удалось определить каталог кэша".to_string())?;
    fs::create_dir_all(&dir).map_err(|e| format!("Не удалось создать кэш: {e}"))?;
    let path = dir.join("latest.json");
    let _ = fs::remove_file(&path);
    curl_download(url, &path, None)?;
    let bytes = fs::read(&path).map_err(|e| format!("Не удалось прочитать манифест: {e}"))?;
    parse_manifest(&bytes).ok_or_else(|| "Манифест обновления повреждён или неполный".to_string())
}

/// Скачать, проверить и распаковать обновление. Возвращает путь к готовому бандлу.
fn download_and_stage(
    manifest: &UpdateManifest,
    events: &SyncSender<WorkerEvent>,
) -> Result<PathBuf, String> {
    // Путь строится из разобранной тройки чисел, а не из сырой строки версии:
    // разделители и «..» в манифесте не могут увести каталог наружу.
    let [major, minor, patch] = parse_version(&manifest.version);
    let dir = cache_dir()
        .ok_or_else(|| "Не удалось определить каталог кэша".to_string())?
        .join("updates")
        .join(format!("v{major}.{minor}.{patch}"));
    fs::create_dir_all(&dir).map_err(|e| format!("Не удалось создать каталог обновления: {e}"))?;
    // Кэш обновлений не должен копиться: старые версии и скрипты прошлых
    // установок удаляем, текущую (загружаемую) не трогаем.
    if let Some(updates_dir) = dir.parent() {
        prune_old_updates(updates_dir, &dir);
    }

    // Раньше архива мог быть скачан целиком — тогда sha256 сойдётся и качать
    // заново не нужно.
    let zip = dir.join("QuikLight.zip");
    let cached_ok = sha256_file(&zip).as_deref() == Some(manifest.sha256.as_str());
    if !cached_ok {
        let _ = fs::remove_file(&zip);
        curl_download(&manifest.url, &zip, Some(events))?;
    }

    let sum = sha256_file(&zip).ok_or_else(|| "Не удалось посчитать SHA-256 архива".to_string())?;
    if sum != manifest.sha256 {
        return Err("Контрольная сумма архива не совпала с манифестом".to_string());
    }

    let unpacked = dir.join("unpacked");
    if unpacked.exists() {
        fs::remove_dir_all(&unpacked)
            .map_err(|e| format!("Не удалось очистить распаковку: {e}"))?;
    }
    fs::create_dir_all(&unpacked)
        .map_err(|e| format!("Не удалось создать каталог распаковки: {e}"))?;
    run_ok(
        Command::new("/usr/bin/ditto")
            .args(["-x", "-k"])
            .arg(&zip)
            .arg(&unpacked),
    )?;

    let app = find_app(&unpacked).ok_or_else(|| "В архиве нет QuikLight.app".to_string())?;
    verify_staged(&app, manifest)?;
    Ok(app)
}

/// Убрать следы прошлых обновлений из каталога `updates/`: каталоги версий
/// (v*) кроме `keep_dir` и скрипты установщиков apply*.sh. Ошибки игнорируем —
/// чистка не должна ломать обновление.
fn prune_old_updates(updates_dir: &Path, keep_dir: &Path) {
    let Ok(entries) = fs::read_dir(updates_dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path == keep_dir {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("apply") && name.ends_with(".sh") {
            let _ = fs::remove_file(&path);
        } else if name.starts_with('v') && path.is_dir() {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// Сертификат релизной подписи по умолчанию (`scripts/release.sh`).
const EXPECTED_AUTHORITY: &str = "QuikLight Dev";

/// Проверка подписи и идентификатора бандла.
///
/// `codesign --verify` удостоверяет лишь самосогласованность подписи —
/// ad-hoc бандл проходит его всегда. Поэтому Authority пинится: если у
/// текущего приложения сертификат есть, staged обязан быть подписан тем же;
/// если текущего нет (ad-hoc сборка) — только релизным сертификатом.
/// Отсутствие Authority у staged — отказ в обоих случаях.
fn verify_codesign_identity(app: &Path) -> Result<(), String> {
    run_ok(
        Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(app),
    )?;

    let report = codesign_report(app).ok_or_else(|| "Не удалось прочитать подпись".to_string())?;
    if field(&report, "Identifier=").as_deref() != Some(BUNDLE_ID) {
        return Err("Обновление собрано не как QuikLight (другой CFBundleIdentifier)".to_string());
    }

    let staged_authority = authority(&report);
    let current_authority = current_app()
        .ok()
        .and_then(|current| codesign_report(&current))
        .and_then(|report| authority(&report));
    let pinned = match (&current_authority, &staged_authority) {
        (Some(current), Some(staged)) => current == staged,
        (None, Some(staged)) => staged == EXPECTED_AUTHORITY,
        (_, None) => false,
    };
    if !pinned {
        return Err(format!(
            "Обновление подписано не тем сертификатом (получено «{}», ожидается «{}»): \
             после установки macOS заново попросит разрешение «Запись экрана»",
            staged_authority
                .as_deref()
                .unwrap_or("без сертификата (ad-hoc)"),
            current_authority.as_deref().unwrap_or(EXPECTED_AUTHORITY),
        ));
    }
    Ok(())
}

/// Проверка скачанного бандла до подмены.
fn verify_staged(app: &Path, manifest: &UpdateManifest) -> Result<(), String> {
    verify_codesign_identity(app)?;

    let staged_version = bundle_version(app)
        .ok_or_else(|| "В обновлении нет CFBundleShortVersionString".to_string())?;
    if staged_version != manifest.version {
        return Err(format!(
            "Версия в бандле ({staged_version}) не совпадает с манифестом ({})",
            manifest.version
        ));
    }

    // Требования к macOS: из манифеста и из самого бандла
    // (LSMinimumSystemVersion). Неизвестная версия ОС при заданном
    // требовании — отказ (fail-closed), а не молчаливый пропуск.
    let mut required: Vec<String> = Vec::new();
    if let Some(min) = &manifest.min_macos {
        required.push(min.clone());
    }
    if let Some(lsmin) = plist_value(app, "LSMinimumSystemVersion") {
        if normalize_dotted(&lsmin).is_some() {
            required.push(lsmin);
        }
    }
    if !required.is_empty() {
        let Some(current) = os_version() else {
            return Err("Не удалось определить версию macOS — установка отменена".to_string());
        };
        for req in &required {
            if parse_version(&current) < parse_version(req) {
                return Err(format!("Обновление требует macOS {req}, а у вас {current}"));
            }
        }
    }
    Ok(())
}

/// Записать скрипт установки и запустить его отдельным процессом: он дождётся
/// выхода приложения, заменит бандл (с откатом при ошибке) и перезапустит его.
pub fn install_and_relaunch(staged: &Path) -> Result<(), String> {
    let target = current_app()?;

    // Повторная проверка staged непосредственно перед установкой: между
    // загрузкой и кликом «Перезапустить» содержимое кэша могли подменить.
    verify_codesign_identity(staged)?;
    let staged_version = bundle_version(staged)
        .ok_or_else(|| "В подготовленном обновлении нет версии".to_string())?;
    if !is_newer(&staged_version, current_version()) {
        return Err(format!(
            "Подготовленная версия {staged_version} не новее текущей {} — установка отменена",
            current_version()
        ));
    }
    if target.to_string_lossy().contains("/AppTranslocation/") {
        return Err(
            "Приложение запущено из временной копии macOS. Переместите QuikLight.app \
             в «Программы» и запустите оттуда"
                .to_string(),
        );
    }
    let log = log_file()?;
    if let Some(parent) = log.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Не удалось создать каталог логов: {e}"))?;
    }
    // Уникальное имя скрипта: предсказуемый общий apply.sh нельзя безопасно
    // перезаписывать, пока предыдущий установщик ещё читает его.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let script = cache_dir()
        .ok_or_else(|| "Не удалось определить каталог кэша".to_string())?
        .join("updates")
        .join(format!("apply-{}-{}.sh", std::process::id(), stamp));
    if let Some(parent) = script.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Не удалось создать каталог: {e}"))?;
        // Старые скрипты/версии из кэша подчищаем и здесь (скрипт прошлого
        // запуска мог завершиться аварийно и не удалить сам себя).
        let keep_dir = staged
            .parent()
            .and_then(Path::parent)
            .unwrap_or(parent)
            .to_path_buf();
        prune_old_updates(parent, &keep_dir);
    }
    fs::write(&script, render_install_script())
        .map_err(|e| format!("Не удалось записать скрипт установки: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&script, fs::Permissions::from_mode(0o600));
    }

    Command::new("/bin/sh")
        .arg(&script)
        .arg(std::process::id().to_string())
        .arg(staged)
        .arg(&target)
        .arg(&log)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Не удалось запустить установщик: {e}"))?;
    Ok(())
}

/// Скрипт установки: `$1` — PID приложения, `$2` — новый бандл, `$3` — целевой
/// бандл, `$4` — лог. Ждём выхода, меняем бандл, при ошибке откатываемся.
pub fn render_install_script() -> String {
    const SCRIPT: &str = r#"#!/bin/sh
# Установка обновления QuikLight (сгенерировано приложением).
set -u
PID="$1"
STAGED="$2"
TARGET="$3"
LOG="$4"
BACKUP="$TARGET.bak"
UNPACKED_DIR="$(dirname "$STAGED")"
VERSION_DIR="$(dirname "$UNPACKED_DIR")"

log() { echo "$(date '+%Y-%m-%d %H:%M:%S') $*" >> "$LOG"; }

# Лог не растёт бесконечно.
if [ -f "$LOG" ] && [ "$(stat -f%z "$LOG" 2>/dev/null || echo 0)" -gt 1048576 ]; then
    : > "$LOG"
fi

log "старт установки: PID $PID, $STAGED -> $TARGET"

i=0
while kill -0 "$PID" 2>/dev/null && [ "$i" -lt 600 ]; do
    sleep 0.2
    i=$((i + 1))
done

# Не дождались выхода приложения — отмена без касания бандла.
if kill -0 "$PID" 2>/dev/null; then
    log "приложение не завершилось за 120 с — установка отменена, бандл не тронут"
    rm -f "$0"
    exit 1
fi

# Повторная проверка подписи staged прямо перед заменой (TOCTOU).
if ! /usr/bin/codesign --verify --deep --strict "$STAGED" 2>/dev/null; then
    log "подпись подготовленного бандла не прошла проверку — установка отменена"
    rm -f "$0"
    exit 1
fi

# Бэкап обязателен и проверяем: при ошибке прерываемся, оригинал не тронут.
rm -rf "$BACKUP"
if ! /usr/bin/ditto "$TARGET" "$BACKUP" || [ ! -d "$BACKUP/Contents" ]; then
    log "не удалось создать резервную копию — установка отменена, оригинал не тронут"
    rm -rf "$BACKUP"
    rm -f "$0"
    exit 1
fi

rm -rf "$TARGET"
if /usr/bin/ditto "$STAGED" "$TARGET" && [ -d "$TARGET/Contents" ]; then
    /usr/bin/xattr -dr com.apple.quarantine "$TARGET" 2>/dev/null
    log "обновление установлено"
    rm -rf "$BACKUP"
    /usr/bin/open "$TARGET"
else
    log "ошибка замены — откат из резервной копии"
    rm -rf "$TARGET"
    if /usr/bin/ditto "$BACKUP" "$TARGET" && [ -d "$TARGET/Contents" ]; then
        log "откат выполнен"
        rm -rf "$BACKUP"
        /usr/bin/open "$TARGET"
    else
        # Бэкап не удаляем: иначе восстанавливать будет не из чего.
        log "ОТКАТ НЕ УДАЛСЯ: рабочая копия сохранена в $BACKUP"
    fi
fi

# Чистка следов установки: staged-бандл, распаковка, скачанный zip,
# каталог версии и сам скрипт.
rm -rf "$STAGED" "$UNPACKED_DIR"
rm -f "$VERSION_DIR/QuikLight.zip"
rmdir "$VERSION_DIR" 2>/dev/null
rm -f "$0"
"#;
    SCRIPT.to_string()
}

// ── путь к запущенному бандлу ──

/// `QuikLight.app` запущенного приложения или `None` для сырого бинарника.
pub fn current_app() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Не удалось определить путь к приложению: {e}"))?;
    // …/QuikLight.app/Contents/MacOS/quiklight-app
    let app = exe
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("app"));
    app.map(Path::to_path_buf).ok_or_else(|| {
        "Обновление доступно только для запуска из QuikLight.app (не из cargo run)".to_string()
    })
}

fn cache_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Caches").join(BUNDLE_ID))
}

fn log_file() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or_else(|| "Не задан HOME".to_string())?;
    Ok(PathBuf::from(home)
        .join("Library/Logs/QuikLight")
        .join("update.log"))
}

fn find_app(dir: &Path) -> Option<PathBuf> {
    // Ищем именно QuikLight.app: первый попавшийся .app в порядке read_dir
    // мог оказаться чужим бандлом из того же архива.
    fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name().and_then(|n| n.to_str()) == Some("QuikLight.app") && path.is_dir()
        })
}

// ── системные утилиты ──

fn curl_download(
    url: &str,
    out: &Path,
    events: Option<&SyncSender<WorkerEvent>>,
) -> Result<(), String> {
    let part = PathBuf::from(format!("{}.part", out.display()));
    let _ = fs::remove_file(&part);
    let mut child = Command::new("/usr/bin/curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            // Протоколы загрузки — как в манифесте; редиректы только http(s).
            "--proto",
            "=https,http,file",
            "--proto-redir",
            "=https,http",
            "--max-filesize",
            "104857600",
            "--max-time",
            "600",
            "--output",
        ])
        .arg(&part)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Не удалось запустить curl: {e}"))?;

    let mut last_reported: Option<u64> = None;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut err_text = String::new();
                if let Some(mut pipe) = child.stderr.take() {
                    use std::io::Read;
                    let _ = pipe.read_to_string(&mut err_text);
                }
                let err_text = err_text.trim();
                if !status.success() {
                    let _ = fs::remove_file(&part);
                    return Err(if err_text.is_empty() {
                        format!("Загрузка не удалась (curl: {status})")
                    } else {
                        format!("Загрузка не удалась: {err_text}")
                    });
                }
                break;
            }
            Ok(None) => {
                if let Some(tx) = events {
                    if let Ok(meta) = fs::metadata(&part) {
                        // Шлём прогресс только при изменении размера.
                        if last_reported != Some(meta.len()) {
                            last_reported = Some(meta.len());
                            let _ = tx.send(WorkerEvent::Update(UpdateEvent::Progress {
                                received: meta.len(),
                            }));
                        }
                    }
                }
                thread::sleep(Duration::from_millis(250));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = fs::remove_file(&part);
                return Err(format!("Ошибка ожидания curl: {error}"));
            }
        }
    }

    fs::rename(&part, out).map_err(|e| format!("Не удалось сохранить загруженный файл: {e}"))
}

/// Запуск внешней утилиты с таймаутом: зависший codesign/ditto не должен
/// блокировать фоновый поток навсегда.
fn run_ok(command: &mut Command) -> Result<(), String> {
    run_ok_timeout(command, Duration::from_secs(60))
}

fn run_ok_timeout(command: &mut Command, timeout: Duration) -> Result<(), String> {
    use std::io::Read;
    let program = command.get_program().to_string_lossy().into_owned();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| format!("Не удалось запустить {program}: {e}"))?;

    let mut out_pipe = child.stdout.take();
    let out_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = out_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let mut err_pipe = child.stderr.take();
    let err_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = err_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_thread.join();
                    let _ = err_thread.join();
                    return Err(format!("{program}: превышено время ожидания ({timeout:?})"));
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                return Err(format!("{program}: ошибка ожидания: {e}"));
            }
        }
    };
    let stderr = err_thread.join().unwrap_or_default();
    let _ = out_thread.join();
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "{program} завершился с ошибкой: {}",
            String::from_utf8_lossy(&stderr).trim()
        ))
    }
}

fn sha256_file(path: &Path) -> Option<String> {
    let output = Command::new("/usr/bin/shasum")
        .args(["-a", "256"])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()?
        .split_whitespace()
        .next()
        .map(str::to_string)
}

/// Вывод `codesign -dv` (печатается в stderr).
fn codesign_report(app: &Path) -> Option<String> {
    let output = Command::new("/usr/bin/codesign")
        .args(["-dv", "--verbose=4"])
        .arg(app)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stderr).into_owned();
    (!text.trim().is_empty()).then_some(text)
}

fn field(report: &str, prefix: &str) -> Option<String> {
    report
        .lines()
        .find_map(|line| line.trim().strip_prefix(prefix))
        .map(|value| value.trim().to_string())
}

/// Подпись, которой подписан бандл (первый `Authority=`).
fn authority(report: &str) -> Option<String> {
    field(report, "Authority=")
}

fn bundle_version(app: &Path) -> Option<String> {
    plist_value(app, "CFBundleShortVersionString")
}

/// Строковое значение из Contents/Info.plist бандла.
fn plist_value(app: &Path, key: &str) -> Option<String> {
    let plist = app.join("Contents/Info.plist");
    let output = Command::new("/usr/bin/plutil")
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(&plist)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?;
    let value = value.trim().to_string();
    (!value.is_empty()).then_some(value)
}

fn os_version() -> Option<String> {
    let output = Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

// ── JSON ──

fn json_string(dict: &NSDictionary<NSString, AnyObject>, key: &str) -> Option<String> {
    let key = NSString::from_str(key);
    let value = dict.objectForKey(&key)?;
    value.downcast_ref::<NSString>().map(ToString::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_ordering() {
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(!is_newer("1.0", "1.0.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.2.0"));
        assert_eq!(parse_version("v1.2.3-rc1"), [1, 2, 3]);
        assert_eq!(parse_version("2"), [2, 0, 0]);
    }

    #[test]
    fn manifest_parsed_and_validated() {
        let sha = "a".repeat(64);
        let json = format!(
            r#"{{"version":"0.2.0","url":"https://example.com/QuikLight.zip","sha256":"{sha}","min_macos":"13.0"}}"#
        );
        let manifest = parse_manifest(json.as_bytes()).expect("манифест должен разобраться");
        assert_eq!(manifest.version, "0.2.0");
        assert_eq!(manifest.url, "https://example.com/QuikLight.zip");
        assert_eq!(manifest.min_macos.as_deref(), Some("13.0"));
    }

    #[test]
    fn manifest_rejects_bad_input() {
        assert!(parse_manifest(b"not json").is_none());
        assert!(parse_manifest(br#"{"version":"1.0.0"}"#).is_none());
        // Короткий sha256.
        assert!(
            parse_manifest(br#"{"version":"1.0.0","url":"https://x/y.zip","sha256":"abc"}"#)
                .is_none()
        );
        // Неподдерживаемая схема URL.
        let sha = "b".repeat(64);
        let json = format!(r#"{{"version":"1.0.0","url":"ftp://x/y.zip","sha256":"{sha}"}}"#);
        assert!(parse_manifest(json.as_bytes()).is_none());
    }

    #[test]
    fn install_script_is_valid_shell() {
        let dir =
            std::env::temp_dir().join(format!("quiklight-update-test-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("временный каталог");
        let script = dir.join("apply.sh");
        fs::write(&script, render_install_script()).expect("запись скрипта");
        let status = Command::new("/bin/sh")
            .arg("-n")
            .arg(&script)
            .status()
            .expect("sh -n");
        let _ = fs::remove_dir_all(&dir);
        assert!(
            status.success(),
            "сгенерированный скрипт должен быть валиден"
        );
    }

    #[test]
    fn install_script_waits_and_rolls_back() {
        let script = render_install_script();
        assert!(script.contains("kill -0 \"$PID\""));
        assert!(script.contains("\"$TARGET.bak\"") || script.contains("BACKUP=\"$TARGET.bak\""));
        assert!(script.contains("/usr/bin/ditto"));
        assert!(script.contains("/usr/bin/open"));
        assert!(script.contains("откат"));
        // Бэкап проверяется до замены; провал бэкапа не трогает оригинал,
        // а бэкап не удаляется при неудачном откате.
        assert!(script.contains("[ ! -d \"$BACKUP/Contents\" ]"));
        assert!(script.contains("установка отменена"));
        assert!(script.contains("ОТКАТ НЕ УДАЛСЯ"));
        // Чистка следов: zip, распаковка и сам скрипт удаляются в конце.
        assert!(script.contains("QuikLight.zip"));
        assert!(script.contains("rm -f \"$0\""));
    }

    #[test]
    fn prune_old_updates_keeps_only_current_version() {
        let base =
            std::env::temp_dir().join(format!("quiklight-prune-test-{}", std::process::id()));
        let updates = base.join("updates");
        let _ = fs::remove_dir_all(&base);
        for name in ["v0.1.0", "v0.2.0", "v0.2.1"] {
            fs::create_dir_all(updates.join(name)).expect("каталог версии");
            fs::write(updates.join(name).join("QuikLight.zip"), b"zip").expect("zip");
        }
        fs::write(updates.join("apply.sh"), b"old").expect("скрипт");
        fs::write(updates.join("apply-1-2.sh"), b"old").expect("скрипт");
        fs::write(updates.join("keep.txt"), b"keep").expect("файл");

        prune_old_updates(&updates, &updates.join("v0.2.1"));

        assert!(updates.join("v0.2.1/QuikLight.zip").exists());
        assert!(!updates.join("v0.1.0").exists());
        assert!(!updates.join("v0.2.0").exists());
        assert!(!updates.join("apply.sh").exists());
        assert!(!updates.join("apply-1-2.sh").exists());
        assert!(updates.join("keep.txt").exists());
        let _ = fs::remove_dir_all(&base);
    }

    /// Сквозной запуск скрипта установки в песочнице: после успешной
    /// установки не должно остаться ни zip, ни распаковки, ни скрипта.
    #[test]
    fn install_script_cleans_up_after_install() {
        let base = std::env::temp_dir().join(format!(
            "quiklight-install-cleanup-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let updates = base.join("updates");
        let version_dir = updates.join("v9.9.9");
        let staged = version_dir.join("unpacked/QuikLight.app");
        let target = base.join("QuikLight.app");
        for app in [&staged, &target] {
            fs::create_dir_all(app.join("Contents/MacOS")).expect("каталоги бандла");
            fs::write(
                app.join("Contents/Info.plist"),
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>\
                 <key>CFBundleExecutable</key><string>dummy</string>\
                 <key>CFBundleIdentifier</key><string>ru.quiklight.macos</string>\
                 </dict></plist>",
            )
            .expect("plist");
            fs::write(app.join("Contents/MacOS/dummy"), b"x").expect("бинарник");
        }
        fs::write(version_dir.join("QuikLight.zip"), b"zip").expect("zip");
        // Маркер пишем ДО подписи: иначе повторная codesign-проверка в
        // скрипте ожидаемо откажет на изменённом бандле.
        fs::write(staged.join("Contents/MARKER"), b"new").expect("маркер staged");
        // Staged должен проходить повторную codesign-проверку скрипта.
        let sign = Command::new("/usr/bin/codesign")
            .args(["--force", "--deep", "-s", "-"])
            .arg(&staged)
            .output()
            .expect("codesign");
        assert!(sign.status.success(), "ad-hoc подпись staged");

        let script = updates.join("apply-test.sh");
        fs::write(&script, render_install_script()).expect("скрипт");
        let log = base.join("update.log");
        // Уже завершённый процесс: скрипт не ждёт.
        let mut child = Command::new("/usr/bin/true").spawn().expect("true");
        let dead_pid = child.id();
        let _ = child.wait();

        let status = Command::new("/bin/sh")
            .arg(&script)
            .arg(dead_pid.to_string())
            .arg(&staged)
            .arg(&target)
            .arg(&log)
            .status()
            .expect("запуск скрипта");
        assert!(status.success(), "скрипт должен завершиться успешно");

        // Установка применилась, мусор убран.
        assert!(target.join("Contents/MARKER").exists());
        assert!(!base.join("QuikLight.app.bak").exists());
        assert!(!version_dir.exists(), "каталог версии должен быть удалён");
        assert!(!script.exists(), "скрипт должен удалить сам себя");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn manifest_rejects_traversal_and_normalizes() {
        let sha = "A".repeat(64);
        // Traversal через версию отклоняется нормализацией.
        let bad = format!(
            r#"{{"version":"0.3.0/../../../evil","url":"https://x/y.zip","sha256":"{sha}"}}"#
        );
        assert!(parse_manifest(bad.as_bytes()).is_none());
        // Мусорный min_macos отклоняет манифест целиком (fail-closed).
        let bad_min = format!(
            r#"{{"version":"0.3.0","url":"https://x/y.zip","sha256":"{sha}","min_macos":"garbage"}}"#
        );
        assert!(parse_manifest(bad_min.as_bytes()).is_none());
        // Префикс v и верхний регистр sha нормализуются к сохраняемым значениям.
        let ok = format!(r#"{{"version":"v0.3.0","url":"https://x/y.zip","sha256":"{sha}"}}"#);
        let manifest = parse_manifest(ok.as_bytes()).expect("должен разобраться");
        assert_eq!(manifest.version, "0.3.0");
        assert_eq!(manifest.sha256, "a".repeat(64));
    }

    #[test]
    fn find_app_prefers_exact_name() {
        let dir =
            std::env::temp_dir().join(format!("quiklight-findapp-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("Other.app")).expect("каталог");
        // Без QuikLight.app — None, а не первый попавшийся .app.
        assert!(find_app(&dir).is_none());
        fs::create_dir_all(dir.join("QuikLight.app")).expect("каталог");
        assert_eq!(
            find_app(&dir).and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())),
            Some("QuikLight.app".to_string())
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_ok_timeout_kills_hanging_process() {
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("5");
        let err = run_ok_timeout(&mut cmd, Duration::from_millis(100))
            .expect_err("sleep должен быть убит по таймауту");
        assert!(err.contains("превышено время"), "got: {err}");
    }

    /// Сквозная проверка на локальном фиде (сеть и GitHub не нужны):
    ///
    /// ```text
    /// QUIKLIGHT_UPDATE_FEED=file:///tmp/qkfeed/latest.json \
    ///     cargo test -p quiklight-app e2e_local_feed -- --ignored
    /// ```
    ///
    /// Фид должен указывать на `.zip` с более новой версией `QuikLight.app`;
    /// как его собрать — см. `scripts/release.sh`.
    #[test]
    #[ignore = "нужен локальный фид обновления (QUIKLIGHT_UPDATE_FEED)"]
    fn e2e_local_feed_downloads_and_stages() {
        let (events, _rx) = std::sync::mpsc::sync_channel(64);
        let manifest = fetch_manifest(&feed_url()).expect("манифест из фида");
        assert!(is_newer(&manifest.version, current_version()));
        let staged = download_and_stage(&manifest, &events).expect("загрузка и проверка");
        assert_eq!(
            bundle_version(&staged).as_deref(),
            Some(manifest.version.as_str()),
            "в распакованном бандле должна быть версия из манифеста"
        );
    }
}
