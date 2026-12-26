//! Registers the bundled OFL Google Sans Flex font with fontconfig so Pango
//! can use the Aster default typography without installing fonts globally.

use std::ffi::CString;
use std::os::raw::{c_char, c_void};
use std::path::Path;

const FONT_BYTES: &[u8] = include_bytes!(
    "../../../assets/fonts/GoogleSansFlex-VariableFont_GRAD,ROND,opsz,slnt,wdth,wght.ttf"
);

#[link(name = "fontconfig")]
unsafe extern "C" {
    fn FcConfigAppFontAddFile(config: *mut c_void, file: *const c_char) -> i32;
}

/// Writes the embedded font to the cache dir if needed and registers it with
/// the current fontconfig configuration. Returns the cached font path when
/// registration succeeded. Failure is non-fatal: Pango falls back to system
/// fonts and a warning is logged by the caller.
pub fn register_bundled_fonts(cache_dir: &Path) -> Result<std::path::PathBuf, String> {
    let font_dir = cache_dir.join("fonts");
    std::fs::create_dir_all(&font_dir).map_err(|e| format!("create {}: {e}", font_dir.display()))?;
    let path = font_dir.join(format!("GoogleSansFlex-{}.ttf", FONT_BYTES.len()));
    let needs_write = std::fs::metadata(&path)
        .map(|m| m.len() != FONT_BYTES.len() as u64)
        .unwrap_or(true);
    if needs_write {
        let tmp = font_dir.join(format!(
            ".GoogleSansFlex-{}.tmp-{}",
            std::process::id(),
            FONT_BYTES.len()
        ));
        std::fs::write(&tmp, FONT_BYTES).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("rename {}: {e}", path.display())
        })?;
    }
    let c_path = CString::new(path.to_string_lossy().as_bytes())
        .map_err(|_| "font path contains NUL".to_string())?;
    let added = unsafe { FcConfigAppFontAddFile(std::ptr::null_mut(), c_path.as_ptr()) };
    if added == 0 {
        return Err("fontconfig rejected the bundled font".into());
    }
    Ok(path)
}
