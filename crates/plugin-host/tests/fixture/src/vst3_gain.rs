// Ported from the `gain` example of the vst3 crate (https://github.com/coupler-rs/vst3-rs,
// examples/gain.rs as published in vst3 0.3.0 on crates.io; MIT OR Apache-2.0,
// Copyright (c) Micah Johnston). Changed for FilmCraft's tests: the plug-in's name and class ids,
// the entry points moved to lib.rs, the crate-level attributes dropped, two argument names in
// Rust style, a main-bus width the tests can change (`filmcraft_fixture_vst3_channels`), a
// side-chain input bus they can add (`filmcraft_fixture_vst3_input_buses`), thread records for
// processing calls, and activations and blocks they can make fail
// (`filmcraft_fixture_vst3_refuse_activation`, `filmcraft_fixture_vst3_fail_process`).
// See ATTRIBUTION.md.

use std::cell::Cell;
use std::ffi::{c_char, c_void, CString};
use std::str::FromStr;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::{ptr, slice};

use vst3::{uid, Class, ComRef, ComWrapper, Steinberg::Vst::*, Steinberg::*};

/// The width of both main buses (2 unless a test changes it); any other width refuses stereo.
static MAIN_CHANNELS: AtomicI32 = AtomicI32::new(2);

/// For the host's tests: sets the main buses' width.
#[no_mangle]
pub extern "C" fn filmcraft_fixture_vst3_channels(n: i32) {
    MAIN_CHANNELS.store(n, Ordering::SeqCst);
}

/// The process mode of the last set-up and of the last block (-1: none).
static MODES: [AtomicI32; 2] = [AtomicI32::new(-1), AtomicI32::new(-1)];

/// For the host's tests: the process mode of the last set-up (`which` 0) or block (1).
#[no_mangle]
pub extern "C" fn filmcraft_fixture_vst3_mode(which: u32) -> i32 {
    MODES.get(which as usize).map_or(-1, |m| m.load(Ordering::SeqCst))
}

/// Blocks fail (`kResultFalse`) while set.
static FAIL_PROCESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// For the host's tests: makes `process` fail (or work again).
#[no_mangle]
pub extern "C" fn filmcraft_fixture_vst3_fail_process(fail: bool) {
    FAIL_PROCESS.store(fail, Ordering::SeqCst);
}

/// Activations refuse while set.
static REFUSE_ACTIVATION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// For the host's tests: makes activation fail (or work again).
#[no_mangle]
pub extern "C" fn filmcraft_fixture_vst3_refuse_activation(refuse: bool) {
    REFUSE_ACTIVATION.store(refuse, Ordering::SeqCst);
}

/// The input buses: the main one, then mono side-chains (1 unless a test changes it).
static INPUT_BUSES: AtomicI32 = AtomicI32::new(1);

/// For the host's tests: sets the number of input buses.
#[no_mangle]
pub extern "C" fn filmcraft_fixture_vst3_input_buses(n: i32) {
    INPUT_BUSES.store(n, Ordering::SeqCst);
}

extern "C" {
    fn pthread_self() -> usize;
}

/// The thread of the last component initialize, setupProcessing, setActive and terminate call,
/// process call, and setProcessing(true) and setProcessing(false) call.
static CALLED_ON: [std::sync::atomic::AtomicUsize; 7] = [const { std::sync::atomic::AtomicUsize::new(0) }; 7];

fn record(call: usize) {
    // SAFETY: always callable.
    CALLED_ON[call].store(unsafe { pthread_self() }, Ordering::SeqCst);
}

/// For the host's tests: the thread (`pthread_self`) of the last call of kind `call` (0
/// initialize, 1 setupProcessing, 2 setActive, 3 terminate, 4 process, 5 setProcessing(true),
/// 6 setProcessing(false)), 0 when there was none.
#[no_mangle]
pub extern "C" fn filmcraft_fixture_vst3_thread(call: u32) -> usize {
    CALLED_ON.get(call as usize).map_or(0, |c| c.load(Ordering::SeqCst))
}

/// For the host's tests: forgets the recorded threads.
#[no_mangle]
pub extern "C" fn filmcraft_fixture_vst3_clear_threads() {
    CALLED_ON.iter().for_each(|c| c.store(0, Ordering::SeqCst));
}

fn copy_cstring(src: &str, dst: &mut [c_char]) {
    let c_string = CString::new(src).unwrap_or_else(|_| CString::default());
    let bytes = c_string.as_bytes_with_nul();

    for (src, dst) in bytes.iter().zip(dst.iter_mut()) {
        *dst = *src as c_char;
    }

    if bytes.len() > dst.len() {
        if let Some(last) = dst.last_mut() {
            *last = 0;
        }
    }
}

fn copy_wstring(src: &str, dst: &mut [TChar]) {
    let mut len = 0;
    for (src, dst) in src.encode_utf16().zip(dst.iter_mut()) {
        *dst = src as TChar;
        len += 1;
    }

    if len < dst.len() {
        dst[len] = 0;
    } else if let Some(last) = dst.last_mut() {
        *last = 0;
    }
}

unsafe fn len_wstring(string: *const TChar) -> usize {
    let mut len = 0;

    while *string.offset(len) != 0 {
        len += 1;
    }

    len as usize
}

const PLUGIN_NAME: &str = "FilmCraft Test Gain";

struct GainProcessor {
    gain: AtomicU64,
}

impl Class for GainProcessor {
    type Interfaces = (IComponent, IAudioProcessor, IProcessContextRequirements);
}

impl GainProcessor {
    const CID: TUID = uid(0x46435447, 0x4149_4E00, 0x0000_0000, 0x0000_0001);

    fn new() -> GainProcessor {
        GainProcessor {
            gain: AtomicU64::new(1.0f64.to_bits()),
        }
    }
}

impl IPluginBaseTrait for GainProcessor {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        record(0);
        kResultOk
    }

    unsafe fn terminate(&self) -> tresult {
        record(3);
        kResultOk
    }
}

impl IComponentTrait for GainProcessor {
    unsafe fn getControllerClassId(&self, class_id: *mut TUID) -> tresult {
        *class_id = GainController::CID;
        kResultOk
    }

    unsafe fn setIoMode(&self, _mode: IoMode) -> tresult {
        kResultOk
    }

    unsafe fn getBusCount(&self, media_type: MediaType, dir: BusDirection) -> i32 {
        match media_type as BusDirections {
            MediaTypes_::kAudio => match dir as BusDirections {
                BusDirections_::kInput => INPUT_BUSES.load(Ordering::SeqCst),
                BusDirections_::kOutput => 1,
                _ => 0,
            },
            MediaTypes_::kEvent => 0,
            _ => 0,
        }
    }

    unsafe fn getBusInfo(
        &self,
        media_type: MediaType,
        dir: BusDirection,
        index: i32,
        bus: *mut BusInfo,
    ) -> tresult {
        match media_type as MediaTypes {
            MediaTypes_::kAudio => match dir as BusDirections {
                BusDirections_::kInput => match index {
                    0 => {
                        let bus = &mut *bus;

                        bus.mediaType = MediaTypes_::kAudio as MediaType;
                        bus.direction = BusDirections_::kInput as BusDirection;
                        bus.channelCount = MAIN_CHANNELS.load(Ordering::SeqCst);
                        copy_wstring("Input", &mut bus.name);
                        bus.busType = BusTypes_::kMain as BusType;
                        bus.flags = BusInfo_::BusFlags_::kDefaultActive as u32;

                        kResultOk
                    }
                    i if i < INPUT_BUSES.load(Ordering::SeqCst) => {
                        let bus = &mut *bus;

                        bus.mediaType = MediaTypes_::kAudio as MediaType;
                        bus.direction = BusDirections_::kInput as BusDirection;
                        bus.channelCount = 1;
                        copy_wstring("Side-chain", &mut bus.name);
                        bus.busType = BusTypes_::kAux as BusType;
                        bus.flags = 0;

                        kResultOk
                    }
                    _ => kInvalidArgument,
                },
                BusDirections_::kOutput => match index {
                    0 => {
                        let bus = &mut *bus;

                        bus.mediaType = MediaTypes_::kAudio as MediaType;
                        bus.direction = BusDirections_::kOutput as BusDirection;
                        bus.channelCount = MAIN_CHANNELS.load(Ordering::SeqCst);
                        copy_wstring("Output", &mut bus.name);
                        bus.busType = BusTypes_::kMain as BusType;
                        bus.flags = BusInfo_::BusFlags_::kDefaultActive as u32 as uint32;

                        kResultOk
                    }
                    _ => kInvalidArgument,
                },
                _ => kInvalidArgument,
            },
            MediaTypes_::kEvent => kInvalidArgument,
            _ => kInvalidArgument,
        }
    }

    unsafe fn getRoutingInfo(
        &self,
        _in_info: *mut RoutingInfo,
        _out_info: *mut RoutingInfo,
    ) -> tresult {
        kNotImplemented
    }

    unsafe fn activateBus(
        &self,
        _media_type: MediaType,
        _dir: BusDirection,
        _index: i32,
        _state: TBool,
    ) -> tresult {
        kResultOk
    }

    unsafe fn setActive(&self, state: TBool) -> tresult {
        record(2);
        if state != 0 && REFUSE_ACTIVATION.load(Ordering::SeqCst) {
            return kResultFalse;
        }
        kResultOk
    }

    unsafe fn setState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }
}

impl IAudioProcessorTrait for GainProcessor {
    unsafe fn setBusArrangements(
        &self,
        inputs: *mut SpeakerArrangement,
        num_ins: i32,
        outputs: *mut SpeakerArrangement,
        num_outs: i32,
    ) -> tresult {
        if num_ins != 1 || num_outs != 1 || MAIN_CHANNELS.load(Ordering::SeqCst) != 2 {
            return kResultFalse;
        }

        if *inputs != SpeakerArr::kStereo || *outputs != SpeakerArr::kStereo {
            return kResultFalse;
        }

        kResultTrue
    }

    unsafe fn getBusArrangement(
        &self,
        dir: BusDirection,
        index: i32,
        arr: *mut SpeakerArrangement,
    ) -> tresult {
        match dir as BusDirections {
            BusDirections_::kInput => {
                if index == 0 {
                    *arr = SpeakerArr::kStereo;
                    kResultOk
                } else {
                    kInvalidArgument
                }
            }
            BusDirections_::kOutput => {
                if index == 0 {
                    *arr = SpeakerArr::kStereo;
                    kResultOk
                } else {
                    kInvalidArgument
                }
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn canProcessSampleSize(&self, symbolic_sample_size: i32) -> tresult {
        match symbolic_sample_size as SymbolicSampleSizes {
            SymbolicSampleSizes_::kSample32 => kResultOk as i32,
            SymbolicSampleSizes_::kSample64 => kNotImplemented as i32,
            _ => kInvalidArgument,
        }
    }

    unsafe fn getLatencySamples(&self) -> u32 {
        // a setting that brings latency, as a look-ahead does: below a quarter of the range
        if f64::from_bits(self.gain.load(Ordering::Relaxed)) < 0.25 { 16 } else { 0 }
    }

    unsafe fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult {
        record(1);
        MODES[0].store((*setup).processMode, Ordering::SeqCst);
        kResultOk
    }

    unsafe fn setProcessing(&self, state: TBool) -> tresult {
        record(if state != 0 { 5 } else { 6 });
        kResultOk
    }

    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        record(4);
        if FAIL_PROCESS.load(Ordering::SeqCst) {
            return kResultFalse;
        }
        let process_data = &*data;
        MODES[1].store(process_data.processMode, Ordering::SeqCst);

        if let Some(param_changes) = ComRef::from_raw(process_data.inputParameterChanges) {
            let param_count = param_changes.getParameterCount();
            for param_index in 0..param_count {
                if let Some(param_queue) =
                    ComRef::from_raw(param_changes.getParameterData(param_index))
                {
                    let param_id = param_queue.getParameterId();
                    let point_count = param_queue.getPointCount();

                    match param_id {
                        0 => {
                            let mut sample_offset = 0;
                            let mut value = 0.0;
                            let result = param_queue.getPoint(
                                point_count - 1,
                                &mut sample_offset,
                                &mut value,
                            );

                            if result == kResultTrue {
                                self.gain.store(value.to_bits(), Ordering::Relaxed);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        let gain = f64::from_bits(self.gain.load(Ordering::Relaxed)) as f32;

        let num_samples = process_data.numSamples as usize;

        // an entry for every bus, inactive ones too: with the bus's declared channel count (the
        // side-chain bus has one) and a valid channel-pointer array (whose pointers may be null)
        if process_data.numInputs != INPUT_BUSES.load(Ordering::SeqCst) || process_data.numOutputs != 1 {
            return kResultOk;
        }

        let input_buses =
            slice::from_raw_parts(process_data.inputs, process_data.numInputs as usize);
        let output_buses =
            slice::from_raw_parts(process_data.outputs, process_data.numOutputs as usize);
        if input_buses[1..].iter().any(|b| b.numChannels != 1 || b.__field0.channelBuffers32.is_null()) {
            return kResultOk;
        }

        let width = MAIN_CHANNELS.load(Ordering::SeqCst);
        if input_buses[0].numChannels != width || output_buses[0].numChannels != width {
            return kResultOk;
        }

        let input_channels = slice::from_raw_parts(
            input_buses[0].__field0.channelBuffers32,
            input_buses[0].numChannels as usize,
        );
        let output_channels = slice::from_raw_parts(
            output_buses[0].__field0.channelBuffers32,
            output_buses[0].numChannels as usize,
        );

        for (input, output) in input_channels.iter().zip(output_channels) {
            let input = slice::from_raw_parts(*input, num_samples);
            let output = slice::from_raw_parts_mut(*output, num_samples);
            for (o, i) in output.iter_mut().zip(input) {
                *o = gain * i;
            }
        }

        kResultOk
    }

    unsafe fn getTailSamples(&self) -> u32 {
        crate::tail_setting()
    }
}

impl IProcessContextRequirementsTrait for GainProcessor {
    unsafe fn getProcessContextRequirements(&self) -> u32 {
        0
    }
}

struct GainController {
    gain: Cell<f64>,
    handler: std::rc::Rc<std::cell::RefCell<Option<vst3::ComPtr<IComponentHandler>>>>,
    attached: std::rc::Rc<Cell<bool>>,
}

impl Class for GainController {
    type Interfaces = (IEditController,);
}

impl GainController {
    const CID: TUID = uid(0x46435447, 0x4149_4E00, 0x0000_0000, 0x0000_0002);

    fn new() -> GainController {
        GainController {
            gain: Cell::new(1.0),
            handler: Default::default(),
            attached: Default::default(),
        }
    }
}

impl IPluginBaseTrait for GainController {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }

    unsafe fn terminate(&self) -> tresult {
        kResultOk
    }
}

impl IEditControllerTrait for GainController {
    unsafe fn setComponentState(&self, _state: *mut IBStream) -> tresult {
        kNotImplemented
    }

    unsafe fn setState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getParameterCount(&self) -> i32 {
        1
    }

    unsafe fn getParameterInfo(&self, param_index: i32, info: *mut ParameterInfo) -> tresult {
        match param_index {
            0 => {
                let info = &mut *info;

                info.id = 0;
                copy_wstring("Gain", &mut info.title);
                copy_wstring("Gain", &mut info.shortTitle);
                copy_wstring("", &mut info.units);
                info.stepCount = 0;
                info.defaultNormalizedValue = 1.0;
                info.unitId = 0;
                info.flags = ParameterInfo_::ParameterFlags_::kCanAutomate as i32;

                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn getParamStringByValue(
        &self,
        id: u32,
        value_normalized: f64,
        string: *mut String128,
    ) -> tresult {
        let slice = unsafe { &mut *string };

        match id {
            0 => {
                let display = value_normalized.to_string();
                copy_wstring(&display, slice);
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn getParamValueByString(
        &self,
        id: u32,
        string: *mut TChar,
        value_normalized: *mut f64,
    ) -> tresult {
        match id {
            0 => {
                let len = len_wstring(string as *const TChar);
                if let Ok(string) =
                    String::from_utf16(slice::from_raw_parts(string as *const u16, len))
                {
                    if let Ok(value) = f64::from_str(&string) {
                        *value_normalized = value;
                        return kResultOk;
                    }
                }
                kInvalidArgument
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn normalizedParamToPlain(&self, id: u32, value_normalized: f64) -> f64 {
        match id {
            0 => value_normalized,
            _ => 0.0,
        }
    }

    unsafe fn plainParamToNormalized(&self, id: u32, plain_value: f64) -> f64 {
        match id {
            0 => plain_value,
            _ => 0.0,
        }
    }

    unsafe fn getParamNormalized(&self, id: u32) -> f64 {
        match id {
            0 => self.gain.get(),
            _ => 0.0,
        }
    }

    unsafe fn setParamNormalized(&self, id: u32, value: f64) -> tresult {
        match id {
            0 => {
                self.gain.set(value);
                self.act(value);
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn setComponentHandler(&self, handler: *mut IComponentHandler) -> tresult {
        let next = ComRef::from_raw(handler).map(|h| h.to_com_ptr());
        let previous = self.handler.replace(next);
        drop(previous);
        kResultOk
    }

    unsafe fn createView(&self, _name: *const c_char) -> *mut IPlugView {
        let view = View {
            handler: self.handler.clone(),
            attached: self.attached.clone(),
            frame: Default::default(),
            timer: Default::default(),
        };
        ComWrapper::new(view).to_com_ptr::<IPlugView>().unwrap().into_raw()
    }
}

// The editor draws nothing. The host's tests drive it through normalized gain values it is given:
// 0.125 makes it move the knob (a gesture to 0.25 then 0.5), 0.375 registers a run loop timer
// that sends 0.75 with no gesture and resizes the view.
impl GainController {
    fn act(&self, value: f64) {
        if !self.attached.get() {
            return;
        }
        if value == 0.125 {
            if let Some(h) = self.handler.borrow().as_ref() {
                unsafe {
                    h.beginEdit(0);
                    h.performEdit(0, 0.25);
                    h.performEdit(0, 0.5);
                    h.endEdit(0);
                }
            }
        } else if value == 0.625 {
            // as a preset loaded in the editor: no edit, only a restart
            self.gain.set(0.875);
            if let Some(h) = self.handler.borrow().as_ref() {
                unsafe { h.restartComponent(vst3::Steinberg::Vst::RestartFlags_::kParamValuesChanged as i32) };
            }
        } else if value == 0.375 {
            ARM.with(|a| a.set(true));
        }
    }
}

thread_local! {
    static ARM: Cell<bool> = const { Cell::new(false) };
}

/// The run loop timer: sends a value once when armed.
struct Timer {
    handler: std::rc::Rc<std::cell::RefCell<Option<vst3::ComPtr<IComponentHandler>>>>,
}

impl Class for Timer {
    type Interfaces = (Linux::ITimerHandler,);
}

impl Linux::ITimerHandlerTrait for Timer {
    unsafe fn onTimer(&self) {
        if ARM.with(|a| a.replace(false)) {
            if let Some(h) = self.handler.borrow().as_ref() {
                h.performEdit(0, 0.75);
            }
        }
    }
}

struct View {
    handler: std::rc::Rc<std::cell::RefCell<Option<vst3::ComPtr<IComponentHandler>>>>,
    attached: std::rc::Rc<Cell<bool>>,
    frame: std::cell::RefCell<Option<vst3::ComPtr<IPlugFrame>>>,
    timer: std::cell::RefCell<Option<vst3::ComPtr<Linux::ITimerHandler>>>,
}

impl Class for View {
    type Interfaces = (IPlugView,);
}

impl IPlugViewTrait for View {
    unsafe fn isPlatformTypeSupported(&self, r#type: FIDString) -> tresult {
        let wanted = std::ffi::CStr::from_ptr(kPlatformTypeX11EmbedWindowID);
        if std::ffi::CStr::from_ptr(r#type) == wanted {
            kResultOk
        } else {
            kResultFalse
        }
    }
    unsafe fn attached(&self, parent: *mut c_void, r#type: FIDString) -> tresult {
        if parent.is_null() || self.isPlatformTypeSupported(r#type) != kResultOk {
            return kResultFalse;
        }
        // a timer on the host's run loop, asked of the frame as real editors do
        if let Some(run_loop) = self.frame.borrow().as_ref().and_then(|f| f.cast::<Linux::IRunLoop>()) {
            use Linux::IRunLoopTrait;
            let timer = ComWrapper::new(Timer { handler: self.handler.clone() }).to_com_ptr::<Linux::ITimerHandler>().unwrap();
            run_loop.registerTimer(timer.as_ptr(), 20);
            *self.timer.borrow_mut() = Some(timer);
        }
        self.attached.set(true);
        kResultOk
    }
    unsafe fn removed(&self) -> tresult {
        self.attached.set(false);
        kResultOk
    }
    unsafe fn onWheel(&self, _distance: f32) -> tresult {
        kResultFalse
    }
    unsafe fn onKeyDown(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
        kResultFalse
    }
    unsafe fn onKeyUp(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
        kResultFalse
    }
    unsafe fn getSize(&self, size: *mut ViewRect) -> tresult {
        *size = ViewRect { left: 0, top: 0, right: 320, bottom: 200 };
        kResultOk
    }
    unsafe fn onSize(&self, _size: *mut ViewRect) -> tresult {
        kResultOk
    }
    unsafe fn onFocus(&self, _state: TBool) -> tresult {
        kResultOk
    }
    unsafe fn setFrame(&self, frame: *mut IPlugFrame) -> tresult {
        let next = ComRef::from_raw(frame).map(|f| f.to_com_ptr());
        let previous = self.frame.replace(next);
        drop(previous);
        kResultOk
    }
    unsafe fn canResize(&self) -> tresult {
        kResultFalse
    }
    unsafe fn checkSizeConstraint(&self, _rect: *mut ViewRect) -> tresult {
        kResultFalse
    }
}

struct Factory {}

impl Class for Factory {
    type Interfaces = (IPluginFactory,);
}

impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, info: *mut PFactoryInfo) -> tresult {
        let info = &mut *info;

        copy_cstring("Vendor", &mut info.vendor);
        copy_cstring("https://example.com", &mut info.url);
        copy_cstring("someone@example.com", &mut info.email);
        info.flags = PFactoryInfo_::FactoryFlags_::kUnicode as int32;

        kResultOk
    }

    unsafe fn countClasses(&self) -> i32 {
        2
    }

    unsafe fn getClassInfo(&self, index: i32, info: *mut PClassInfo) -> tresult {
        match index {
            0 => {
                let info = &mut *info;
                info.cid = GainProcessor::CID;
                info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
                copy_cstring("Audio Module Class", &mut info.category);
                copy_cstring(PLUGIN_NAME, &mut info.name);

                kResultOk
            }
            1 => {
                let info = &mut *info;
                info.cid = GainController::CID;
                info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
                copy_cstring("Component Controller Class", &mut info.category);
                copy_cstring(PLUGIN_NAME, &mut info.name);

                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn createInstance(
        &self,
        cid: FIDString,
        iid: FIDString,
        obj: *mut *mut c_void,
    ) -> tresult {
        let instance = match *(cid as *const TUID) {
            GainProcessor::CID => Some(
                ComWrapper::new(GainProcessor::new())
                    .to_com_ptr::<FUnknown>()
                    .unwrap(),
            ),
            GainController::CID => Some(
                ComWrapper::new(GainController::new())
                    .to_com_ptr::<FUnknown>()
                    .unwrap(),
            ),
            _ => None,
        };

        if let Some(instance) = instance {
            let ptr = instance.as_ptr();
            ((*(*ptr).vtbl).queryInterface)(ptr, iid as *mut TUID, obj)
        } else {
            kInvalidArgument
        }
    }
}

/// The factory `GetPluginFactory` returns.
pub fn factory() -> *mut IPluginFactory {
    ComWrapper::new(Factory {}).to_com_ptr::<IPluginFactory>().unwrap().into_raw()
}
