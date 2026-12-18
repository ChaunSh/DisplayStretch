//! Platform-specific layer. Every module in this directory may contain unsafe
//! Win32/COM/D3D11/WGC calls; callers above this layer use safe Rust types.

pub mod capture_wgc;
pub mod display_topo;
pub mod render_d3d11;
pub mod runtime;
pub mod vdd_bridge;
