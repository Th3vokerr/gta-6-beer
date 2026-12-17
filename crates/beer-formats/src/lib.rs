//! Platform-level data formats, shared by every Xbox Series title.
//!
//! Each module is pure (bytes in, bytes out, no I/O): [`texture`] (the
//! GPU's tiled texture layouts and copies to and from linear rows). Planned:
//! packed textures (texpack), audio codecs (XMA2, Opus), and the zlib streams used by
//! hardware decompression.

pub mod abc;
pub mod texpack;
pub mod texpack_fast;
pub mod gfx;
pub mod texture;
pub mod xma;
