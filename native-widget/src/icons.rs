use std::collections::HashMap;

use windows::Win32::Graphics::Direct2D::{ID2D1Bitmap, ID2D1RenderTarget};
use windows::Win32::Graphics::Imaging::{
    GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapPaletteTypeMedianCut, WICDecodeMetadataCacheOnLoad,
};

include!(concat!(env!("OUT_DIR"), "/embedded_icons.rs"));

/// 将构建期嵌入的 PNG/JPG Provider 图标按需经 Windows WIC 解码为 Direct2D 位图并缓存
pub struct IconAtlas {
    cache: HashMap<String, Option<ID2D1Bitmap>>,
}

impl IconAtlas {
    pub fn new() -> Self {
        Self {
            cache: HashMap::new(),
        }
    }

    /// 切换 RenderTarget（尺寸变更重建 WIC 画布）时必须清空绑定到旧 RenderTarget 的位图缓存
    pub fn clear(&mut self) {
        self.cache.clear();
    }

    pub fn get_or_load(
        &mut self,
        provider: &str,
        wic: &IWICImagingFactory,
        rt: &ID2D1RenderTarget,
    ) -> Option<&ID2D1Bitmap> {
        if !self.cache.contains_key(provider) {
            let bmp = embedded_provider_icon(provider)
                .and_then(|bytes| decode_d2d_bitmap(bytes, wic, rt));
            self.cache.insert(provider.to_string(), bmp);
        }
        self.cache.get(provider).and_then(|opt| opt.as_ref())
    }
}

fn decode_d2d_bitmap(
    bytes: &[u8],
    wic: &IWICImagingFactory,
    rt: &ID2D1RenderTarget,
) -> Option<ID2D1Bitmap> {
    unsafe {
        let stream = wic.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let decoder = wic
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let converter = wic.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeMedianCut,
            )
            .ok()?;
        rt.CreateBitmapFromWicBitmap(&converter, None).ok()
    }
}
