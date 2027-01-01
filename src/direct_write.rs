// SPDX-License-Identifier: Apache-2.0
// Unified Pure-Rust text system adapter for Windows (ISO/IEC 14496-22:2026).
//
// Delegates all shaping, BiDi, fallback, variable-axis, and outline/COLR/bitmap rasterization
// to `gpui_wgpu::UnifiedTextSystem`, while keeping Windows-specific hooks for:
// - System UI font query (`SPI_GETICONTITLELOGFONT`, fallback `"Segoe UI"`)
// - ClearType subpixel rendering preference (`SPI_GETFONTSMOOTHINGTYPE == FE_FONTSMOOTHINGCLEARTYPE`)
// - DirectWrite `IDWriteFactory5::GetSystemFontSet` local file discovery (Microsoft Store font
//   packages & registry-registered user fonts outside `%WINDIR%\Fonts`)
// - Synthetic bold/italic for CJK families without bold/italic faces

use std::borrow::Cow;
use std::ffi::{OsString, c_uint, c_void};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use gpui::{
    Bounds, DevicePixels, Font, FontId, FontMetrics, FontRun, GlyphId, LineLayout,
    MissingGlyphSink, Pixels, PlatformTextSystem, RenderGlyphParams, SharedString, Size,
    TextRenderingMode,
};
use gpui_util::ResultExt;
use gpui_wgpu::UnifiedTextSystem;
use windows::{
    Win32::{
        Graphics::{
            DirectWrite::{
                DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory5,
                IDWriteLocalFontFileLoader,
            },
            Gdi::LOGFONTW,
        },
        UI::WindowsAndMessaging::{
            FE_FONTSMOOTHINGCLEARTYPE, SPI_GETFONTSMOOTHINGTYPE, SPI_GETICONTITLELOGFONT,
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
        },
    },
    core::Interface,
};

use crate::DirectXDevices;

/// Windows text system backed by the cross-platform Pure-Rust `UnifiedTextSystem`.
///
/// Retains the `DirectWriteTextSystem` name and `new`/`handle_gpu_lost`/`clear_gpu_state`
/// methods for drop-in compatibility with `WindowsPlatform`. Because `COLR` v0/v1 and all
/// outlines render in pure Rust via `skrifa` + `zeno` + `tiny-skia`, no Direct3D/Direct2D
/// device state is needed in the text system.
pub(crate) struct DirectWriteTextSystem {
    inner: UnifiedTextSystem,
}

impl DirectWriteTextSystem {
    pub(crate) fn new(_directx_devices: Option<&DirectXDevices>) -> Result<Self> {
        let system_ui_font_name = get_system_ui_font_name();
        let system_subpixel_rendering = get_system_subpixel_rendering();

        let inner = UnifiedTextSystem::new(system_ui_font_name.as_ref());
        inner.set_rendering_mode(if system_subpixel_rendering {
            TextRenderingMode::Subpixel
        } else {
            TextRenderingMode::Grayscale
        });
        inner.set_synthetic_styles_enabled(true);
        inner.register_family_alias(".SystemUIFont", system_ui_font_name.as_ref());

        // Enumerate additional fonts registered via DirectWrite (e.g. Microsoft Store font
        // packages). Respect `IBIS_DWRITE_FONT_UPDATE_CHECK=0` (K0114) so headless batch
        // export processes can skip DirectWrite factory creation and rely on the directory scan.
        if std::env::var_os("IBIS_DWRITE_FONT_UPDATE_CHECK").is_none_or(|v| v != "0") {
            register_dwrite_system_font_files(&inner);
        }

        Ok(Self { inner })
    }

    pub(crate) fn handle_gpu_lost(&self, _directx_devices: &DirectXDevices) -> Result<()> {
        Ok(())
    }

    pub(crate) fn clear_gpu_state(&self) {}
}

impl PlatformTextSystem for DirectWriteTextSystem {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.inner.add_fonts(fonts)
    }

    fn set_missing_glyph_sink(&self, sink: Option<Arc<dyn MissingGlyphSink>>) {
        self.inner.set_missing_glyph_sink(sink);
    }

    fn all_font_names(&self) -> Vec<String> {
        self.inner.all_font_names()
    }

    fn font_id(&self, font: &Font) -> Result<FontId> {
        self.inner.font_id(font)
    }

    fn prewarm_fonts(&self, font_ids: &[FontId]) {
        self.inner.prewarm_fonts(font_ids);
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        self.inner.font_metrics(font_id)
    }

    fn font_data(&self, font_id: FontId) -> Option<(Arc<Vec<u8>>, u32)> {
        self.inner.font_data(font_id)
    }

    fn font_tables(&self, font_id: FontId, tags: &[[u8; 4]]) -> Option<(Arc<Vec<u8>>, u32)> {
        self.inner.font_tables(font_id, tags)
    }

    fn font_file(&self, font_id: FontId) -> Option<(PathBuf, u32)> {
        self.inner.font_file(font_id)
    }

    fn synthetic_style(&self, font_id: FontId) -> (bool, bool) {
        self.inner.synthetic_style(font_id)
    }

    fn font_variations(&self, font_id: FontId) -> Vec<([u8; 4], f32)> {
        self.inner.font_variations(font_id)
    }

    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        self.inner.typographic_bounds(font_id, glyph_id)
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        self.inner.advance(font_id, glyph_id)
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.inner.glyph_for_char(font_id, ch)
    }

    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        self.inner.glyph_raster_bounds(params)
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        self.inner.rasterize_glyph(params, raster_bounds)
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        self.inner.layout_line(text, font_size, runs)
    }

    fn recommended_rendering_mode(
        &self,
        font_id: FontId,
        font_size: Pixels,
    ) -> TextRenderingMode {
        self.inner.recommended_rendering_mode(font_id, font_size)
    }
}

/// Discovers local font files registered with DirectWrite (including Microsoft Store font
/// packages and per-user registry installs) and registers them zero-copy with `UnifiedTextSystem`.
fn register_dwrite_system_font_files(inner: &UnifiedTextSystem) {
    let factory: IDWriteFactory5 = match unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) } {
        Ok(f) => f,
        Err(_) => return,
    };
    let Ok(font_set) = (unsafe { factory.GetSystemFontSet() }) else {
        return;
    };
    let count = unsafe { font_set.GetFontCount() };
    for index in 0..count {
        let Ok(face_ref) = (unsafe { font_set.GetFontFaceReference(index) }) else {
            continue;
        };
        let Ok(font_file) = (unsafe { face_ref.GetFontFile() }) else {
            continue;
        };
        let Ok(loader) = (unsafe { font_file.GetLoader() }) else {
            continue;
        };
        let Ok(local_loader) = loader.cast::<IDWriteLocalFontFileLoader>() else {
            continue;
        };
        let mut key_ptr: *mut c_void = std::ptr::null_mut();
        let mut key_size = 0u32;
        if unsafe { font_file.GetReferenceKey(&mut key_ptr, &mut key_size) }.is_err()
            || key_ptr.is_null()
            || key_size == 0
        {
            continue;
        }
        let Ok(path_len) =
            (unsafe { local_loader.GetFilePathLengthFromKey(key_ptr, key_size) })
        else {
            continue;
        };
        if path_len == 0 {
            continue;
        }
        let mut wide = vec![0u16; path_len as usize + 1];
        if unsafe { local_loader.GetFilePathFromKey(key_ptr, key_size, &mut wide) }.is_err() {
            continue;
        }
        let trimmed_len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        let path = PathBuf::from(OsString::from_wide(&wide[..trimmed_len]));
        let _ = inner.add_system_font_file(&path);
    }
}

fn get_system_subpixel_rendering() -> bool {
    let mut value = c_uint::default();
    let result = unsafe {
        SystemParametersInfoW(
            SPI_GETFONTSMOOTHINGTYPE,
            0,
            Some((&mut value) as *mut c_uint as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default(),
        )
    };
    if result.log_err().is_some() {
        value == FE_FONTSMOOTHINGCLEARTYPE
    } else {
        true
    }
}

fn get_system_ui_font_name() -> SharedString {
    unsafe {
        let mut info: LOGFONTW = std::mem::zeroed();
        let font_family = if SystemParametersInfoW(
            SPI_GETICONTITLELOGFONT,
            std::mem::size_of::<LOGFONTW>() as u32,
            Some(&mut info as *mut _ as _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .log_err()
        .is_none()
        {
            "Segoe UI".into()
        } else {
            let font_name = String::from_utf16_lossy(&info.lfFaceName);
            font_name.trim_matches(char::from(0)).to_owned().into()
        };
        log::info!("Use {} as UI font.", font_family);
        font_family
    }
}
