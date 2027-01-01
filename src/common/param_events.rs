use std::ffi::c_char;

use maolan_clap::{
    events::{EventBuilder, InputEvents, OutputEvents, ParamValue},
    ffi::{
        CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_PARAM_GESTURE_BEGIN, CLAP_EVENT_PARAM_GESTURE_END,
        CLAP_EVENT_PARAM_VALUE, clap_event_header, clap_event_param_gesture,
    },
    id::ClapId,
};
use std::mem::size_of;

pub const PARAM_WORDS: usize = 16;
pub type ParamBits = [u64; PARAM_WORDS];

pub trait ClapParamId: Copy + Clone + PartialEq + Eq + Send + Sync + 'static {
    const COUNT: usize;
    fn as_index(self) -> usize;
    fn from_raw(id: u32) -> Option<Self>;
}

pub trait SharedStateExt<P: ClapParamId> {
    fn params_get(&self, id: P) -> f64;
    fn set_gesture_active(&self, id: P, active: bool);
    fn is_gesture_active(&self, id: P) -> bool;
    fn set_param_from_host(&self, id: P, value: f64);
    fn take_pending_param_notifications(&self) -> ParamBits;
    fn requeue_pending_param_notifications(&self, bits: ParamBits);
    fn take_pending_gesture_begin(&self) -> ParamBits;
    fn requeue_pending_gesture_begin(&self, bits: ParamBits);
    fn take_pending_gesture_end(&self) -> ParamBits;
    fn requeue_pending_gesture_end(&self, bits: ParamBits);
}

impl<P: ClapParamId, S: SharedStateExt<P>> SharedStateExt<P> for std::sync::Arc<S> {
    fn params_get(&self, id: P) -> f64 {
        (**self).params_get(id)
    }
    fn set_gesture_active(&self, id: P, active: bool) {
        (**self).set_gesture_active(id, active);
    }
    fn is_gesture_active(&self, id: P) -> bool {
        (**self).is_gesture_active(id)
    }
    fn set_param_from_host(&self, id: P, value: f64) {
        (**self).set_param_from_host(id, value);
    }
    fn take_pending_param_notifications(&self) -> ParamBits {
        (**self).take_pending_param_notifications()
    }
    fn requeue_pending_param_notifications(&self, bits: ParamBits) {
        (**self).requeue_pending_param_notifications(bits);
    }
    fn take_pending_gesture_begin(&self) -> ParamBits {
        (**self).take_pending_gesture_begin()
    }
    fn requeue_pending_gesture_begin(&self, bits: ParamBits) {
        (**self).requeue_pending_gesture_begin(bits);
    }
    fn take_pending_gesture_end(&self) -> ParamBits {
        (**self).take_pending_gesture_end()
    }
    fn requeue_pending_gesture_end(&self, bits: ParamBits) {
        (**self).requeue_pending_gesture_end(bits);
    }
}

pub fn copy_str_to_array<const N: usize>(source: &str, target: &mut [c_char; N]) {
    target.fill(0);
    for (dst, src) in target.iter_mut().zip(source.as_bytes().iter().copied()) {
        *dst = src as c_char;
    }
}

pub fn apply_param_events<P: ClapParamId, S: SharedStateExt<P>>(
    shared: &S,
    events: &InputEvents<'_>,
    sanitize: impl Fn(P, f64) -> f64,
) {
    for index in 0..events.size() {
        let header = events.get(index);
        if header.space_id() != CLAP_CORE_EVENT_SPACE_ID {
            continue;
        }
        match header.r#type() {
            t if t == CLAP_EVENT_PARAM_GESTURE_BEGIN as u16 => {
                let gesture = unsafe {
                    &*((header.as_clap_event_header() as *const clap_event_header)
                        as *const clap_event_param_gesture)
                };
                if let Some(id) = P::from_raw(gesture.param_id) {
                    shared.set_gesture_active(id, true);
                }
            }
            t if t == CLAP_EVENT_PARAM_GESTURE_END as u16 => {
                let gesture = unsafe {
                    &*((header.as_clap_event_header() as *const clap_event_header)
                        as *const clap_event_param_gesture)
                };
                if let Some(id) = P::from_raw(gesture.param_id) {
                    shared.set_gesture_active(id, false);
                }
            }
            t if t == CLAP_EVENT_PARAM_VALUE as u16 => {
                if let Ok(param) = header.param_value() {
                    let raw: u32 = param.param_id().into();
                    if let Some(id) = P::from_raw(raw) {
                        if shared.is_gesture_active(id) {
                            continue;
                        }
                        let incoming = sanitize(id, param.value());
                        shared.set_param_from_host(id, incoming);
                    }
                }
            }
            _ => {}
        }
    }
}

pub fn emit_pending_param_events_to_host<P: ClapParamId, S: SharedStateExt<P>>(
    shared: &S,
    out_events: &mut OutputEvents<'_>,
) {
    let pending_begin = shared.take_pending_gesture_begin();
    let pending_values = shared.take_pending_param_notifications();
    let pending_end = shared.take_pending_gesture_end();

    if pending_begin.iter().all(|bits| *bits == 0)
        && pending_values.iter().all(|bits| *bits == 0)
        && pending_end.iter().all(|bits| *bits == 0)
    {
        return;
    }

    let mut failed_begin = [0_u64; PARAM_WORDS];
    let mut failed_values = [0_u64; PARAM_WORDS];
    let mut failed_end = [0_u64; PARAM_WORDS];
    for phase in 0..3 {
        for id in (0..P::COUNT).filter_map(|i| P::from_raw(i as u32)) {
            let index = id.as_index();
            let word = index / 64;
            let bit = 1_u64 << (index % 64);
            match phase {
                0 if pending_begin[word] & bit != 0 => {
                    let begin = ParamGesture::begin(ClapId::from(index as u16));
                    if out_events.try_push(begin).is_err() {
                        failed_begin[word] |= bit;
                    }
                }
                1 if pending_values[word] & bit != 0 => {
                    let event_builder = ParamValue::build()
                        .param_id(ClapId::from(index as u16))
                        .value(shared.params_get(id));
                    let event = event_builder.event();
                    if out_events.try_push(event).is_err() {
                        failed_values[word] |= bit;
                    }
                }
                2 if pending_end[word] & bit != 0 => {
                    let end = ParamGesture::end(ClapId::from(index as u16));
                    if out_events.try_push(end).is_err() {
                        failed_end[word] |= bit;
                    }
                }
                _ => {}
            }
        }
    }

    shared.requeue_pending_gesture_begin(failed_begin);
    shared.requeue_pending_param_notifications(failed_values);
    shared.requeue_pending_gesture_end(failed_end);
}

#[derive(Debug, Copy, Clone)]
pub struct ParamGesture {
    inner: clap_event_param_gesture,
}

impl ParamGesture {
    pub fn begin(id: ClapId) -> Self {
        Self::new(id, CLAP_EVENT_PARAM_GESTURE_BEGIN as u16)
    }

    pub fn end(id: ClapId) -> Self {
        Self::new(id, CLAP_EVENT_PARAM_GESTURE_END as u16)
    }

    pub fn new(id: ClapId, event_type: u16) -> Self {
        Self {
            inner: clap_event_param_gesture {
                header: clap_event_header {
                    size: size_of::<clap_event_param_gesture>() as u32,
                    time: 0,
                    space_id: CLAP_CORE_EVENT_SPACE_ID,
                    r#type: event_type,
                    flags: 0,
                },
                param_id: id.into(),
            },
        }
    }
}

impl maolan_clap::events::Event for ParamGesture {
    fn header(&self) -> &maolan_clap::events::Header {
        unsafe { maolan_clap::events::Header::new_unchecked(&self.inner.header) }
    }
}
