//! `tascam_core` — the portable domain logic for the Takeup app.
//!
//! No UI, no platform assumptions beyond the [`fs::FileSystem`] trait. This is
//! the layer the Flutter app will call through `flutter_rust_bridge`, and the
//! same code the CLI dogfoods.

pub mod command;
pub mod device;
pub mod error;
pub mod fs;
pub mod model;
pub mod scan;

pub use command::{
    redo, revert, validate_name, ClearTrack, Command, CommandStack, CreateSong, ImportTrack,
    ImportTracks, MoveTrack, PhaseInvertTrack, RenameSong, SwapTrack, DEVICE_NAME_LIMIT,
};
pub use device::{
    all_profiles, detect_profile, profile_by_id, Caps, DeviceDisplay, DeviceProfile,
    Op1FieldProfile, StripSpec, TascamProfile, TrackLayout, OP1_FIELD, TASCAM,
};
pub use error::{CoreError, Result};
pub use model::{Song, SongStatus, Track, TrackKind};
