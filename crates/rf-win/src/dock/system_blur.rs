//! DWM's pre-blurred host backdrop, clipped to the island or its growing panel.
//! A whole-window acrylic accent also blurs a Dock window's transparent margins on Windows 10.
//! GPUI owns the front composition target; this visual lives in the target behind it.

use std::cell::{OnceCell, RefCell};
use std::collections::BTreeMap;

use windows::System::{DispatcherQueue, DispatcherQueueController};
use windows::UI::Composition::{CompositionRoundedRectangleGeometry, Compositor, Desktop::DesktopWindowTarget, SpriteVisual, Visual};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::{CreateDispatcherQueueController, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions};
use windows::core::{Interface, Result};
use windows_numerics::{Vector2, Vector3};

struct Factory {
    compositor: Compositor,
    _queue: Option<DispatcherQueueController>,
}

impl Factory {
    fn new() -> Result<Self> {
        let queue = if DispatcherQueue::GetForCurrentThread().is_ok() {
            None
        } else {
            let options = DispatcherQueueOptions {
                dwSize: size_of::<DispatcherQueueOptions>() as u32,
                threadType: DQTYPE_THREAD_CURRENT,
                apartmentType: DQTAT_COM_NONE,
            };
            Some(unsafe { CreateDispatcherQueueController(options) }?)
        };
        Ok(Self { compositor: Compositor::new()?, _queue: queue })
    }
}

struct Surface {
    target: DesktopWindowTarget,
    visual: SpriteVisual,
    clip: Option<CompositionRoundedRectangleGeometry>,
}

impl Surface {
    fn new(factory: &Factory, hwnd: isize, bounds: Option<([f32; 4], f32)>) -> Result<Self> {
        let compositor = &factory.compositor;
        let visual = compositor.CreateSpriteVisual()?;
        visual.SetBrush(&compositor.CreateHostBackdropBrush()?)?;
        let clip = if let Some((shape, radius)) = bounds {
            let geometry = compositor.CreateRoundedRectangleGeometry()?;
            set_bounds(&visual, &geometry, shape, radius)?;
            visual.SetClip(&compositor.CreateGeometricClipWithGeometry(&geometry)?)?;
            Some(geometry)
        } else {
            // A regular menu or thumbnail strip occupies its client area, including after a resize.
            visual.SetRelativeSizeAdjustment(Vector2::one())?;
            None
        };
        let interop: ICompositorDesktopInterop = compositor.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(HWND(hwnd as *mut _), false) }?;
        target.SetRoot(&visual)?;
        Ok(Self { target, visual, clip })
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        let _ = self.target.SetRoot(None::<&Visual>);
        let _ = self.target.Close();
    }
}

fn set_bounds(visual: &SpriteVisual, geometry: &CompositionRoundedRectangleGeometry, [x, y, w, h]: [f32; 4], radius: f32) -> Result<()> {
    let size = Vector2::new(w.max(0.0), h.max(0.0));
    let r = radius.clamp(0.0, size.X.min(size.Y) * 0.5);
    visual.SetOffset(Vector3::new(x, y, 0.0))?;
    visual.SetSize(size)?;
    geometry.SetSize(size)?;
    geometry.SetCornerRadius(Vector2::new(r, r))
}

// All callers run on the Dock window thread. The growth animation addresses the same surface
// by HWND as its owning popup, which detaches it when the window is hidden.
thread_local! {
    static FACTORY: OnceCell<Result<Factory>> = const { OnceCell::new() };
    static SURFACES: RefCell<BTreeMap<isize, Surface>> = const { RefCell::new(BTreeMap::new()) };
}

pub fn attach(hwnd: isize, bounds: Option<([f32; 4], f32)>) -> bool {
    if hwnd == 0 {
        return false;
    }
    let result = FACTORY.with(|slot| {
        let factory = slot.get_or_init(Factory::new).as_ref().map_err(Clone::clone)?;
        Surface::new(factory, hwnd, bounds)
    });
    match result {
        Ok(surface) => {
            SURFACES.with_borrow_mut(|surfaces| surfaces.insert(hwnd, surface));
            true
        }
        Err(e) => {
            log::warn!("dock: cannot create the clipped system backdrop for {hwnd:#x}: {e}");
            false
        }
    }
}

pub fn set_shape(hwnd: isize, shape: [f32; 4], radius: f32) {
    SURFACES.with_borrow_mut(|surfaces| {
        if let Some(s) = surfaces.get(&hwnd)
            && let Some(geometry) = &s.clip
            && let Err(e) = set_bounds(&s.visual, geometry, shape, radius)
        {
            log::warn!("dock: removing the system backdrop after a resize error: {e}");
            surfaces.remove(&hwnd);
        }
    });
}

pub fn is_attached(hwnd: isize) -> bool {
    SURFACES.with_borrow(|surfaces| surfaces.contains_key(&hwnd))
}

pub fn detach(hwnd: isize) {
    SURFACES.with_borrow_mut(|surfaces| surfaces.remove(&hwnd));
}
