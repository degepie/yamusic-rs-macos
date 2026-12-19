/// Имя приложения для людей: заголовок окна, трей, диспетчер задач, Discord, список устройств
/// в аккаунте Яндекса. В коде доступно как `env!("APP_NAME")`.
const APP_NAME: &str = "Яндекс Музыка RS";

fn main() {
    println!("cargo:rustc-env=APP_NAME={APP_NAME}");
    build_version();
    slint_build::compile_with_config(
        "ui/app.slint",
        slint_build::CompilerConfiguration::new()
            .with_style("fluent".into())
            // Стенду (фича ui-test) нужны имена элементов в дереве MCP.
            .with_debug_info(std::env::var_os("CARGO_FEATURE_UI_TEST").is_some()),
    )
    .unwrap();
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        resources::embed();
    }
}

/// Версия для людей: версия пакета, «dev» форка и коммит сборки — `1.2.1 · dev 664a533`.
/// В коде — `env!("BUILD_VERSION")`. Без git остаётся `1.2.1 · dev`. Полный SHA коммита —
/// `env!("BUILD_COMMIT")`: по нему обновлялка сверяется с nightly. Пустой без git и при
/// незакоммиченных правках: такую сборку обновлялка не трогает.
fn build_version() {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let pkg = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let version = match git(&["rev-parse", "--short=7", "HEAD"]) {
        Some(hash) => format!("{pkg} · dev {hash}"),
        None => format!("{pkg} · dev"),
    };
    println!("cargo:rustc-env=BUILD_VERSION={version}");
    let dirty = git(&["status", "--porcelain", "--untracked-files=no"]).is_none_or(|s| !s.is_empty());
    let commit = if dirty { None } else { git(&["rev-parse", "HEAD"]) };
    println!("cargo:rustc-env=BUILD_COMMIT={}", commit.unwrap_or_default());
    // Новый коммит — новая версия: пересобрать, когда сдвинулся HEAD или ветка.
    for path in ["HEAD", "packed-refs"] {
        if let Some(p) = git(&["rev-parse", "--git-path", path]) {
            println!("cargo:rerun-if-changed={p}");
        }
    }
    if let Some(head) = git(&["symbolic-ref", "-q", "HEAD"]) {
        if let Some(p) = git(&["rev-parse", "--git-path", &head]) {
            println!("cargo:rerun-if-changed={p}");
        }
    }
}

/// Ресурсы exe: описание (его показывают диспетчер задач и свойства файла) и значок из
/// `icons/app.ico`. Без rc.exe exe собирается без ресурсов.
#[cfg(windows)]
mod resources {
    use super::APP_NAME;
    use std::path::{Path, PathBuf};

    pub fn embed() {
        let Some(rc) = find_rc() else {
            println!("cargo:warning=rc.exe не найден, exe без значка и описания");
            return;
        };
        let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
        let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("icons").join("app.ico");
        println!("cargo:rerun-if-changed={}", icon.display());
        std::fs::copy(&icon, out.join("app.ico")).expect("icons/app.ico");
        let script = format!("#pragma code_page(65001)\n1 ICON \"app.ico\"\n{}", version_info());
        std::fs::write(out.join("app.rc"), script).unwrap();

        let res = out.join("app.res");
        let ok = std::process::Command::new(rc)
            .current_dir(&out)
            .args(["/nologo", "/fo"])
            .arg(&res)
            .arg("app.rc")
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            println!("cargo:rustc-link-arg-bins={}", res.display());
        } else {
            println!("cargo:warning=rc.exe завершился с ошибкой, exe без значка и описания");
        }
    }

    fn version_info() -> String {
        let version = std::env::var("CARGO_PKG_VERSION").unwrap();
        let exe = std::env::var("CARGO_PKG_NAME").unwrap();
        let nums: Vec<&str> = version.split(['.', '-']).take(3).collect();
        let num = format!("{},0", nums.join(","));
        format!(
            r#"1 VERSIONINFO
FILEVERSION {num}
PRODUCTVERSION {num}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "041904B0"
    BEGIN
      VALUE "FileDescription", "{APP_NAME}"
      VALUE "ProductName", "{APP_NAME}"
      VALUE "FileVersion", "{version}"
      VALUE "ProductVersion", "{version}"
      VALUE "InternalName", "{exe}"
      VALUE "OriginalFilename", "{exe}.exe"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x419, 1200
  END
END
"#
        )
    }

    fn find_rc() -> Option<PathBuf> {
        let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut vers: Vec<PathBuf> = std::fs::read_dir(kits).ok()?.filter_map(|e| e.ok().map(|e| e.path())).collect();
        vers.sort();
        vers.into_iter().rev().map(|v| v.join("x64").join("rc.exe")).find(|p| p.exists())
    }
}
