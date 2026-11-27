//! Tectonic mode: windows live on an unbounded 2D plane, the monitors are a
//! camera sliding over it, and windows never overlap (colliding windows push
//! each other aside like tectonic plates).
//!
//! - `space`: world/camera model and bookmarks (pure data)
//! - `tectonic`: the collision solver and free-spot placement (pure, tested)
//! - `anim`: easing for camera pans and plate slides
//! - `core`: how the window manager core uses all of the above

pub mod anim;
mod core;
pub mod space;
pub mod tectonic;

pub use space::World;
