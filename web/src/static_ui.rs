//! Статические файлы страницы (`COMMUNICATION_V1.md` §8, §8.1).
//!
//! Страница собирается отдельно (TASK-0087) и лежит в каталоге из `server.ui_dir`. Имена путей проверяются:
//! выход за каталог, скрытые файлы и обратные косые черты отклоняются. Данные страницы не кэшируются:
//! кэш оболочки ведёт service worker по версии сборки.

use std::path::{Path, PathBuf};

/// Каталог страницы.
#[derive(Debug)]
pub struct Ui {
    root: PathBuf,
}

/// Файл страницы.
#[derive(Debug)]
pub struct UiFile {
    pub bytes: Vec<u8>,
    pub content_type: &'static str,
}

impl Ui {
    /// Страница из каталога.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Каталог страницы.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Читает файл по пути запроса. `None` — путь недопустим или файла нет.
    pub fn read(&self, request_path: &str) -> Option<UiFile> {
        let path = resolve(&self.root, request_path)?;
        let bytes = std::fs::read(&path).ok()?;
        if path.is_dir() {
            return None;
        }
        Some(UiFile {
            bytes,
            content_type: content_type(&path),
        })
    }
}

/// Путь файла внутри каталога; `None` — путь недопустим.
#[must_use]
pub fn resolve(root: &Path, request_path: &str) -> Option<PathBuf> {
    if request_path.contains("//") {
        return None;
    }
    let trimmed = request_path.trim_start_matches('/');
    if trimmed.is_empty() {
        return Some(root.join("index.html"));
    }
    let mut path = root.to_path_buf();
    for segment in trimmed.split('/') {
        let allowed = !segment.is_empty()
            && segment != "."
            && segment != ".."
            && !segment.starts_with('.')
            && !segment.contains('\\')
            && !segment.contains('\0');
        if !allowed {
            return None;
        }
        path.push(segment);
    }
    Some(path)
}

/// Тип содержимого по расширению.
#[must_use]
pub fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json; charset=utf-8",
        Some("webmanifest") => "application/manifest+json; charset=utf-8",
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("webp") => "image/webp",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_inside_the_root_only() {
        let root = Path::new("/srv/aurora-web/ui");
        assert_eq!(resolve(root, "/"), Some(root.join("index.html")));
        assert_eq!(
            resolve(root, "/assets/app.js"),
            Some(root.join("assets").join("app.js"))
        );
        for bad in [
            "/../etc/passwd",
            "/assets/../../etc/passwd",
            "//etc/passwd",
            "/.env",
            "/assets\\./x",
            "/a//b",
        ] {
            assert_eq!(resolve(root, bad), None, "{bad}");
        }
    }

    #[test]
    fn content_types() {
        assert_eq!(
            content_type(Path::new("a.html")),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            content_type(Path::new("a.js")),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type(Path::new("a.css")), "text/css; charset=utf-8");
        assert_eq!(
            content_type(Path::new("manifest.webmanifest")),
            "application/manifest+json; charset=utf-8"
        );
        assert_eq!(content_type(Path::new("icon.png")), "image/png");
        assert_eq!(
            content_type(Path::new("sw.js")),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type(Path::new("noext")), "application/octet-stream");
    }
}
