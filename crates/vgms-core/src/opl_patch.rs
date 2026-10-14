//! OPL instruments: finding them in a register log, and writing them back.
//!
//! A VGM or a DRO holds nothing but timed register writes. An "instrument"
//! exists only as the operator-register state of a channel at the instant its
//! key-on bit rises -- so this module's first job is a decompilation: walk the
//! stream, snapshot each voice as it is keyed, and fold the snapshots that are
//! the same timbre into one [`OplPatch`].
//!
//! Three things a naive snapshot gets wrong, and what is done about each:
//!
//! - **Volume is not timbre.** Drivers scale velocity and fade by rewriting the
//!   carrier's total level. The level is normalised out of a patch's identity,
//!   so one instrument played at forty velocities is one patch, not forty.
//! - **Identity is per key-on, not per channel.** Two drums alternating on one
//!   channel are two patches; one patch cycling through nine channels is one.
//! - **A write is not a mutation until time passes.** Drivers load a patch and
//!   key it in one zero-time burst, in either order. The snapshot is taken when
//!   the clock next advances, so both orders give the same patch.
//!
//! Only the YM3812 (alone or as a dual pair) and the YMF262 are modelled, which
//! are the OPLs the editor's projection covers.
//!
//! | module | holds |
//! |---|---|
//! | [`slots`] | which operator slots and registers belong to which voice |
//! | [`patch`] | the patch itself, its fields, and its identity |
//! | [`extract`] | the key-on-edge walker that yields a [`PatchSet`] |
//! | [`audition`] | a one-note VGM for hearing a patch on its own |
//! | [`live`] | the register writes that key a note by hand, on a chip already running |
//! | [`wopl`] | the libADLMIDI instrument (`.opli`) and bank (`.wopl`) files |
//! | [`rewrite`] | re-emitting a song with an instrument changed |
//! | [`macros`] | what every note of an instrument does after its key-on, and software LFOs |
//! | [`fui`] | a Furnace instrument file, the one export that carries a macro |

pub mod audition;
pub mod extract;
pub mod fui;
pub mod live;
pub mod macros;
pub mod patch;
pub mod rewrite;
pub mod slots;
#[cfg(test)]
pub(crate) mod test_song;
pub mod wopl;

pub use audition::{Audition, audition_vgm};
pub use extract::{
    AutomationEvent, ExtractOptions, ExtractWarning, NoteInstance, PatchEntry, PatchId, PatchSet,
    Pitch, PitchEvent, extract, extract_vgm,
};
pub use patch::{
    FieldSet, OpField, Operator, OplPatch, PatchField, PatchIdentity, PatchKind, WAVEFORM_NAMES,
};
pub use slots::{ChannelId, DrumKind};
