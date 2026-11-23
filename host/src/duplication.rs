use crate::screen::{Damage, Geometry, PixelMove, PixelRect};
use anyhow::{Result, ensure};
use image::RgbImage;
use std::{
    mem::size_of,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU64, Ordering},
    },
};
use windows::{
    Win32::{
        Foundation::{HMODULE, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
    core::Interface,
};

static SERIAL: LazyLock<AtomicU64> = LazyLock::new(|| {
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    AtomicU64::new(seed.as_nanos() as u64)
});

pub struct Capture {
    pub geometry: Geometry,
    output: IDXGIOutputDuplication,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    staging: Option<ID3D11Texture2D>,
    last: Option<(Arc<RgbImage>, Damage)>,
}

impl Capture {
    pub fn open(geometry: Geometry) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            for a in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(a) else {
                    break;
                };
                for i in 0.. {
                    let Ok(output) = adapter.EnumOutputs(i) else {
                        break;
                    };
                    let desc = output.GetDesc()?;
                    let r = desc.DesktopCoordinates;
                    if !desc.AttachedToDesktop.as_bool()
                        || desc.Rotation != DXGI_MODE_ROTATION_IDENTITY
                        || (r.left, r.top, r.right - r.left, r.bottom - r.top)
                            != (
                                geometry.left,
                                geometry.top,
                                geometry.width as i32,
                                geometry.height as i32,
                            )
                    {
                        continue;
                    }
                    let mut device = None;
                    let mut context = None;
                    D3D11CreateDevice(
                        &adapter.cast::<IDXGIAdapter>()?,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )?;
                    let device = device.unwrap();
                    let output = output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)?;
                    return Ok(Self {
                        geometry,
                        output,
                        device,
                        context: context.unwrap(),
                        staging: None,
                        last: None,
                    });
                }
            }
        }
        anyhow::bail!("selected output does not support desktop duplication")
    }

    pub fn next(&mut self) -> Result<Option<(Arc<RgbImage>, Damage)>> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        unsafe {
            match self.output.AcquireNextFrame(0, &mut info, &mut resource) {
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(self.last.clone()),
                other => other?,
            }
            let result = if info.LastPresentTime == 0 && self.last.is_some() {
                Ok(())
            } else if let Some(resource) = resource.as_ref() {
                self.read(&info, resource)
            } else {
                Err(anyhow::anyhow!("missing desktop surface"))
            };
            self.output.ReleaseFrame()?;
            result?;
        }
        Ok(self.last.clone())
    }

    fn read(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO, resource: &IDXGIResource) -> Result<()> {
        let (width, height) = (self.geometry.width, self.geometry.height);
        let full = PixelRect {
            x: 0,
            y: 0,
            w: width,
            h: height,
        };
        let rect = |r: RECT| -> Result<PixelRect> {
            ensure!(
                r.left >= 0
                    && r.top >= 0
                    && r.right > r.left
                    && r.bottom > r.top
                    && r.right <= width as i32
                    && r.bottom <= height as i32,
                "invalid desktop rectangle"
            );
            Ok(PixelRect {
                x: r.left as u32,
                y: r.top as u32,
                w: (r.right - r.left) as u32,
                h: (r.bottom - r.top) as u32,
            })
        };
        let mut moves = Vec::new();
        let mut dirty = Vec::new();
        unsafe {
            let bytes = info.TotalMetadataBufferSize;
            if self.last.is_some() && bytes > 0 && bytes <= 8192 {
                let mut used = 0;
                let mut raw = vec![
                    DXGI_OUTDUPL_MOVE_RECT::default();
                    bytes as usize / size_of::<DXGI_OUTDUPL_MOVE_RECT>() + 1
                ];
                self.output
                    .GetFrameMoveRects(bytes, raw.as_mut_ptr(), &mut used)?;
                for m in raw
                    .into_iter()
                    .take(used as usize / size_of::<DXGI_OUTDUPL_MOVE_RECT>())
                {
                    let dst = rect(m.DestinationRect)?;
                    let p = m.SourcePoint;
                    ensure!(
                        p.x >= 0
                            && p.y >= 0
                            && p.x as u32 <= width - dst.w
                            && p.y as u32 <= height - dst.h,
                        "invalid move source"
                    );
                    moves.push(PixelMove {
                        sx: p.x as u32,
                        sy: p.y as u32,
                        dst,
                    });
                }
                let mut raw = vec![RECT::default(); bytes as usize / size_of::<RECT>() + 1];
                self.output
                    .GetFrameDirtyRects(bytes, raw.as_mut_ptr(), &mut used)?;
                for r in raw.into_iter().take(used as usize / size_of::<RECT>()) {
                    dirty.push(rect(r)?);
                }
            }
            if moves.is_empty() && dirty.is_empty() || moves.len() + dirty.len() > 128 {
                moves.clear();
                dirty = vec![full];
            }
            let surface: ID3D11Texture2D = resource.cast()?;
            if self.staging.is_none() {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                surface.GetDesc(&mut desc);
                ensure!(
                    desc.Width == width
                        && desc.Height == height
                        && desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM,
                    "unexpected desktop surface"
                );
                desc.Usage = D3D11_USAGE_STAGING;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                desc.BindFlags = 0;
                desc.MiscFlags = 0;
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut self.staging))?;
            }
            let staging = self.staging.as_ref().unwrap();
            self.context.CopyResource(staging, &surface);
            let mut mapping = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapping))?;
            let pitch = mapping.RowPitch as usize;
            if mapping.pData.is_null() || pitch < width as usize * 4 {
                self.context.Unmap(staging, 0);
                anyhow::bail!("invalid desktop surface pitch");
            }
            let source =
                std::slice::from_raw_parts(mapping.pData.cast::<u8>(), pitch * height as usize);
            let (mut pixels, before) = self
                .last
                .take()
                .map(|(p, d)| (p, d.serial))
                .unwrap_or_else(|| (Arc::new(RgbImage::new(width, height)), 0));
            let out = Arc::make_mut(&mut pixels).as_mut();
            for r in moves.iter().map(|m| &m.dst).chain(dirty.iter()) {
                for y in r.y..r.y + r.h {
                    let start = y as usize * pitch + r.x as usize * 4;
                    let offset = ((y * width + r.x) * 3) as usize;
                    for (dst, src) in out[offset..offset + r.w as usize * 3]
                        .chunks_exact_mut(3)
                        .zip(source[start..start + r.w as usize * 4].chunks_exact(4))
                    {
                        dst.copy_from_slice(&[src[2], src[1], src[0]]);
                    }
                }
            }
            self.context.Unmap(staging, 0);
            self.last = Some((
                pixels,
                Damage {
                    before,
                    serial: SERIAL.fetch_add(1, Ordering::Relaxed),
                    moves,
                    dirty,
                },
            ));
        }
        Ok(())
    }
}
