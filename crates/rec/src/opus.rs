//! Minimal libopus encoder binding (48 kHz, 20 ms frames, interleaved float).

use std::ffi::c_int;

#[repr(C)]
struct OpusEncoder {
    _p: [u8; 0],
}

unsafe extern "C" {
    fn opus_encoder_create(fs: i32, channels: c_int, application: c_int, error: *mut c_int) -> *mut OpusEncoder;
    fn opus_encode_float(st: *mut OpusEncoder, pcm: *const f32, frame_size: c_int, data: *mut u8, max: i32) -> i32;
    fn opus_encoder_ctl(st: *mut OpusEncoder, request: c_int, ...) -> c_int;
    fn opus_encoder_destroy(st: *mut OpusEncoder);
}

const OPUS_APPLICATION_AUDIO: c_int = 2049;
const OPUS_APPLICATION_RESTRICTED_LOWDELAY: c_int = 2051;
const OPUS_SET_VBR_REQUEST: c_int = 4006;
const OPUS_SET_BITRATE_REQUEST: c_int = 4002;
const OPUS_GET_LOOKAHEAD_REQUEST: c_int = 4027;

pub const FRAME: usize = 960;

pub struct Encoder {
    st: *mut OpusEncoder,
    pub channels: usize,
    pub pre_skip: u16,
}

// The encoder is only used from one thread at a time.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(channels: usize, bitrate: i32) -> Result<Encoder, String> {
        let mut err = 0;
        let st = unsafe { opus_encoder_create(48_000, channels as c_int, OPUS_APPLICATION_AUDIO, &mut err) };
        if st.is_null() || err != 0 {
            return Err(format!("opus_encoder_create failed ({err})"));
        }
        let mut look: i32 = 0;
        unsafe {
            opus_encoder_ctl(st, OPUS_SET_BITRATE_REQUEST, bitrate as c_int);
            opus_encoder_ctl(st, OPUS_GET_LOOKAHEAD_REQUEST, &mut look as *mut i32);
        }
        Ok(Encoder { st, channels, pre_skip: look.max(0) as u16 })
    }

    /// Low delay, constant bitrate (stream mode: Moonlight's audio FEC needs equal packet sizes).
    pub fn low_delay_cbr(channels: usize, bitrate: i32) -> Result<Encoder, String> {
        let mut err = 0;
        let st = unsafe { opus_encoder_create(48_000, channels as c_int, OPUS_APPLICATION_RESTRICTED_LOWDELAY, &mut err) };
        if st.is_null() || err != 0 {
            return Err(format!("opus_encoder_create failed ({err})"));
        }
        unsafe {
            opus_encoder_ctl(st, OPUS_SET_BITRATE_REQUEST, bitrate as c_int);
            opus_encoder_ctl(st, OPUS_SET_VBR_REQUEST, 0 as c_int);
        }
        Ok(Encoder { st, channels, pre_skip: 0 })
    }

    /// Encodes one frame of `samples` per channel (2.5 to 60 ms).
    pub fn encode_frame(&mut self, pcm: &[f32], samples: usize) -> Result<Vec<u8>, String> {
        debug_assert_eq!(pcm.len(), samples * self.channels);
        let mut out = vec![0u8; 1500];
        let n = unsafe { opus_encode_float(self.st, pcm.as_ptr(), samples as c_int, out.as_mut_ptr(), out.len() as i32) };
        if n < 0 {
            return Err(format!("opus_encode_float failed ({n})"));
        }
        out.truncate(n as usize);
        Ok(out)
    }

    /// Encodes one 20 ms frame (`FRAME` × channels samples).
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Vec<u8>, String> {
        debug_assert_eq!(pcm.len(), FRAME * self.channels);
        let mut out = vec![0u8; 1500];
        let n = unsafe { opus_encode_float(self.st, pcm.as_ptr(), FRAME as c_int, out.as_mut_ptr(), out.len() as i32) };
        if n < 0 {
            return Err(format!("opus_encode_float failed ({n})"));
        }
        out.truncate(n as usize);
        Ok(out)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { opus_encoder_destroy(self.st) }
    }
}
