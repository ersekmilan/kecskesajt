//! Platform-level data formats, shared by every Xbox Series title.
//!
//! Each module is pure (bytes in, bytes out, no I/O): [`texture`] (the
//! GPU's tiled texture layouts and copies to and from linear rows),
//! [`pagetable`] (the title-memory page table the GPU's shaders look
//! addresses up in), [`extents`] (where the copies a submission flushed
//! sit in memory, so a byte window reaches only the copies that can
//! hold it), [`bcpack`] (BCPack texture decompression) and [`xma`] (the XMA2
//! audio decoder). Opus and the zlib streams used by hardware decompression
//! are decoded in `winmac-hle`, with `opus-pure` and `miniz_oxide`.

/// Flash (ActionScript) byte code and movies, from earlier GPL-3.0-or-later projects (see NOTICE): the button prompts.
pub mod abc;
pub mod bcpack;
pub mod extents;
pub mod gfx;
pub mod pagetable;
pub mod texture;
pub mod xma;
