//! VGM and VGZ: the command stream, the GD3 tag, and the container.

pub mod audit;
pub mod channels;
pub mod data;
pub mod edit;
pub mod file;
pub(crate) mod gzip;
pub mod header;
pub mod io;
pub mod projection;
pub mod stream;
pub mod version;

pub use crate::util::VGM_SAMPLE_RATE;
pub use audit::HeaderFinding;
pub use channels::{ChannelInfo, channels_of};
pub use data::{Gd3Tag, VgmMeta};
pub use edit::{InsertSide, StreamEdit};
pub use file::{RegionReport, VgmBody, VgmFile};
pub use header::{ChipKind, ChipSettings, ChipUse, ExtraHeader, ExtraVolume, VgmHeader};
pub use projection::{OplProjection, opl_type_of};
pub use stream::{ChipTarget, VgmCommand, VgmFindTarget, VgmStream};
