//! Realtime audio path: device-independent [`pipeline`] plus cpal duplex I/O
//! ([`processor`]).

pub mod pipeline;
pub mod processor;

pub use processor::{
    enumerate_devices, list_devices, recording_dir, session_recording_paths, stream_denoise,
    AudioDevice, LiveHandle, LiveOptions, LiveTelemetry, RealtimeError,
};
