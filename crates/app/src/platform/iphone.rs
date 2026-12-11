//! A USB-connected iPhone's screen on macOS, as video: CoreMediaIO exposes
//! the phone as an AVFoundation capture device once
//! `kCMIOHardwarePropertyAllowScreenCaptureDevices` is on, and an
//! `AVCaptureSession` hands its frames (IOSurface-backed `CVPixelBuffer`s)
//! to the window, which draws them with `Window::paint_surface`. Video only:
//! nothing here can touch, press or power the phone.
//!
//! Camera permission (an iPhone's screen is a camera to macOS): listing the
//! phones ([`list`]) and reading the permission ([`access`]) never ask the
//! user. Only [`request_access`] (`+requestAccessForMediaType:`) asks, and
//! creating an `AVCaptureDeviceInput` would ask too while the user hasn't
//! answered, so [`Mirror::start`] refuses to run before access is granted.

use std::ffi::{c_char, c_void};
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, Once};
use std::thread;

use block2::RcBlock;
use gentle_core::devices::{CameraAccess, Device, Platform, State};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceInput,
    AVCaptureOutput, AVCaptureSession, AVCaptureVideoDataOutput,
    AVCaptureVideoDataOutputSampleBufferDelegate, AVMediaTypeMuxed, AVMediaTypeVideo,
};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_media::CMSampleBuffer;
use objc2_core_video::{
    CVPixelBuffer, kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString};

/// The model AVFoundation gives an iPhone's (or iPad's) screen device.
const IOS_SCREEN_MODEL: &str = "iOS Device";

/// The connected iPhones whose screen can be shown, as connected devices.
/// Turns on CoreMediaIO's screen devices the first time (the phone shows up
/// a moment later, on a following call). Never asks for the camera: it only
/// enumerates devices, it opens none.
pub fn list() -> Vec<Device> {
    allow_screen_capture_devices();
    let Some(muxed) = (unsafe { AVMediaTypeMuxed }) else {
        return Vec::new();
    };
    // SAFETY: A class method returning the devices connected now. The
    // discovery session that replaces it needs macOS 14 for external
    // devices; the app's floor is lower.
    #[allow(deprecated)]
    let devices = unsafe { AVCaptureDevice::devicesWithMediaType(muxed) };
    devices
        .iter()
        .filter_map(|device| {
            // SAFETY: Plain property reads.
            let (model, id, name) = unsafe {
                (
                    device.modelID().to_string(),
                    device.uniqueID().to_string(),
                    device.localizedName().to_string(),
                )
            };
            (model == IOS_SCREEN_MODEL).then_some(Device {
                platform: Platform::Ios,
                id,
                name,
                state: State::Ready,
                os: None,
                physical: true,
            })
        })
        .collect()
}

/// The camera permission as macOS has it now; reading it never asks.
pub fn access() -> CameraAccess {
    let Some(video) = (unsafe { AVMediaTypeVideo }) else {
        return CameraAccess::Restricted;
    };
    // SAFETY: A class method with a valid media type.
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(video) } {
        AVAuthorizationStatus::Authorized => CameraAccess::Authorized,
        AVAuthorizationStatus::Denied => CameraAccess::Denied,
        AVAuthorizationStatus::Restricted => CameraAccess::Restricted,
        _ => CameraAccess::NotDetermined,
    }
}

/// Ask the user for the camera (macOS shows its dialog once; later calls
/// answer at once). The receiver gets a message when the user answered.
pub fn request_access() -> async_channel::Receiver<()> {
    let (sender, answered) = async_channel::bounded(1);
    let Some(video) = (unsafe { AVMediaTypeVideo }) else {
        return answered;
    };
    let handler = RcBlock::new(move |_granted: Bool| {
        let _ = sender.try_send(());
    });
    // SAFETY: A valid media type; AVFoundation copies the block and calls it
    // on a queue of its own.
    unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(video, &handler) };
    answered
}

/// A running capture of one iPhone's screen. Dropping it stops the session.
pub struct Mirror {
    session: Retained<AVCaptureSession>,
    output: Retained<AVCaptureVideoDataOutput>,
    sink: Retained<FrameSink>,
    queue: Retained<AnyObject>,
    shared: Arc<Shared>,
    ready: async_channel::Receiver<()>,
}

impl Mirror {
    /// Capture the iPhone with this id (from [`list`]). Only once camera
    /// access is granted: before that, opening the device would make macOS
    /// ask outside the tab's own request.
    pub fn start(id: &str) -> Result<Self, String> {
        if access() != CameraAccess::Authorized {
            return Err("camera access is not granted".into());
        }
        // SAFETY: AVFoundation calls with objects made here; the session is
        // configured before it runs, and started off the main thread
        // (`startRunning` blocks until the device streams).
        unsafe {
            let device = AVCaptureDevice::deviceWithUniqueID(&NSString::from_str(id))
                .ok_or_else(|| "the iPhone is not available".to_string())?;
            let input = AVCaptureDeviceInput::deviceInputWithDevice_error(&device)
                .map_err(|error| error.localizedDescription().to_string())?;
            let session = AVCaptureSession::new();
            if !session.canAddInput(&input) {
                return Err("the iPhone's screen can't be captured".into());
            }
            session.addInput(&input);

            let output = AVCaptureVideoDataOutput::new();
            output.setAlwaysDiscardsLateVideoFrames(true);
            let format = NSNumber::new_u32(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange);
            let settings = NSDictionary::<NSString, AnyObject>::from_slices(
                &[ns_string(kCVPixelBufferPixelFormatTypeKey)],
                &[&*(Retained::as_ptr(&format).cast::<AnyObject>())],
            );
            output.setVideoSettings(Some(&settings));

            let (sender, ready) = async_channel::bounded(1);
            let shared = Arc::new(Shared {
                frame: Mutex::new(None),
                ready: sender,
            });
            let sink = FrameSink::new(shared.clone());
            let queue = dispatch_queue_create(c"gentle-shell.iphone-frames".as_ptr(), ptr_null());
            let queue = Retained::from_raw(queue)
                .ok_or_else(|| "no queue for the iPhone's frames".to_string())?;
            let delegate =
                ProtocolObject::<dyn AVCaptureVideoDataOutputSampleBufferDelegate>::from_ref(
                    &*sink,
                );
            let _: () = msg_send![
                &output,
                setSampleBufferDelegate: delegate,
                queue: &*queue
            ];
            if !session.canAddOutput(&output) {
                return Err("the iPhone's screen can't be captured".into());
            }
            session.addOutput(&output);

            let running = SendSession(session.clone());
            thread::Builder::new()
                .name("iphone-start".into())
                .spawn(move || {
                    let running = running;
                    running.0.startRunning();
                })
                .map_err(|e| e.to_string())?;
            Ok(Self {
                session,
                output,
                sink,
                queue,
                shared,
                ready,
            })
        }
    }

    /// The newest frame, once one arrived.
    pub fn frame(&self) -> Option<CFRetained<CVPixelBuffer>> {
        let frame = self.shared.frame.lock().ok()?;
        frame.as_ref().map(|buffer| buffer.0.clone())
    }

    /// Signals once per new frame (coalesced). Ends when the mirror is
    /// dropped.
    pub fn ready(&self) -> async_channel::Receiver<()> {
        self.ready.clone()
    }
}

impl Drop for Mirror {
    fn drop(&mut self) {
        // `stopRunning` blocks until the device stops; not on the main thread.
        // The output then lets go of the delegate before the delegate and
        // its queue are released (at the end of the thread).
        let stopping = Stopping {
            session: self.session.clone(),
            output: self.output.clone(),
            _sink: self.sink.clone(),
            _queue: self.queue.clone(),
        };
        let _ = thread::Builder::new()
            .name("iphone-stop".into())
            .spawn(move || {
                let stopping = stopping;
                // SAFETY: AVCaptureSession may be started and stopped from any
                // thread; clearing the delegate (nil delegate, nil queue) is
                // the documented way to stop callbacks, and the delegate and
                // queue stay retained by `stopping` until after it.
                unsafe {
                    stopping.session.stopRunning();
                    let _: () = msg_send![
                        &stopping.output,
                        setSampleBufferDelegate: None::<&AnyObject>,
                        queue: None::<&AnyObject>
                    ];
                }
            });
    }
}

/// What the capture queue and the window share.
struct Shared {
    frame: Mutex<Option<Buffer>>,
    ready: async_channel::Sender<()>,
}

struct Buffer(CFRetained<CVPixelBuffer>);

// SAFETY: CoreVideo buffers are reference counted atomically, and nothing
// writes to a buffer once the capture hands it out.
unsafe impl Send for Buffer {}

struct SendSession(Retained<AVCaptureSession>);

// SAFETY: Apple documents AVCaptureSession's start and stop as callable from
// a background queue (they block); nothing else is called through it.
unsafe impl Send for SendSession {}

/// What a dropped [`Mirror`] stops on its own thread, released in order
/// once the session stopped and the delegate is cleared.
struct Stopping {
    session: Retained<AVCaptureSession>,
    output: Retained<AVCaptureVideoDataOutput>,
    _sink: Retained<FrameSink>,
    _queue: Retained<AnyObject>,
}

// SAFETY: as for `SendSession`; the output's delegate setter is callable
// from any thread, the sink only holds an `Arc` of thread-safe state, and
// the queue is a dispatch queue (thread-safe by design).
unsafe impl Send for Stopping {}

struct SinkIvars {
    shared: Arc<Shared>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and this class has no
    // Drop of its own beyond its ivars.
    #[unsafe(super(NSObject))]
    #[name = "GentleShellIphoneFrameSink"]
    #[ivars = SinkIvars]
    struct FrameSink;

    unsafe impl NSObjectProtocol for FrameSink {}

    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for FrameSink {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn did_output(
            &self,
            _output: &AVCaptureOutput,
            sample: &CMSampleBuffer,
            _connection: &AVCaptureConnection,
        ) {
            // SAFETY: The sample is valid for this call; its image buffer
            // (not owned by the caller) is retained before the call returns.
            let Some(image) = NonNull::new(unsafe { CMSampleBufferGetImageBuffer(sample) })
                .map(|image| unsafe { CFRetained::retain(image) })
            else {
                return;
            };
            let shared = &self.ivars().shared;
            if let Ok(mut frame) = shared.frame.lock() {
                *frame = Some(Buffer(image));
            }
            let _ = shared.ready.try_send(());
        }
    }
);

impl FrameSink {
    fn new(shared: Arc<Shared>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(SinkIvars { shared });
        // SAFETY: NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// Make iPhones and iPads on USB available as capture devices (off by
/// default in every process). Asks nothing of the user.
fn allow_screen_capture_devices() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let address = CmioPropertyAddress {
            selector: K_CMIO_HARDWARE_PROPERTY_ALLOW_SCREEN_CAPTURE_DEVICES,
            scope: K_CMIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            element: K_CMIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let allow: u32 = 1;
        // SAFETY: The system object, a valid address, no qualifier and a
        // UInt32 as the property's data.
        unsafe {
            CMIOObjectSetPropertyData(
                K_CMIO_OBJECT_SYSTEM_OBJECT,
                &address,
                0,
                ptr_null(),
                size_of::<u32>() as u32,
                (&allow as *const u32).cast(),
            );
        }
    });
}

fn ns_string(string: &CFString) -> &NSString {
    // SAFETY: CFString and NSString are toll-free bridged.
    unsafe { &*(string as *const CFString).cast::<NSString>() }
}

fn ptr_null<T>() -> *const T {
    std::ptr::null()
}

#[repr(C)]
struct CmioPropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

const K_CMIO_OBJECT_SYSTEM_OBJECT: u32 = 1;
/// `'yes '`.
const K_CMIO_HARDWARE_PROPERTY_ALLOW_SCREEN_CAPTURE_DEVICES: u32 = u32::from_be_bytes(*b"yes ");
/// `'glob'`.
const K_CMIO_OBJECT_PROPERTY_SCOPE_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
const K_CMIO_OBJECT_PROPERTY_ELEMENT_MAIN: u32 = 0;

#[link(name = "CoreMediaIO", kind = "framework")]
unsafe extern "C" {
    fn CMIOObjectSetPropertyData(
        object: u32,
        address: *const CmioPropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        data_size: u32,
        data: *const c_void,
    ) -> i32;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    /// The sample's frame, owned by the sample (+0).
    fn CMSampleBufferGetImageBuffer(sample: &CMSampleBuffer) -> *mut CVPixelBuffer;
}

unsafe extern "C" {
    /// libdispatch (part of libSystem): a serial queue for the frames.
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut AnyObject;
}
