//! UI-independent RigelCut project, toolpath, and controller APIs.

pub mod arrange;
pub mod device;
pub mod discover;
pub mod dxf;
mod fonts;
pub mod gcode;
pub mod gcode_parse;
pub mod geom;
#[cfg(test)]
mod golden;
pub mod i18n;
pub mod import;
pub mod jobgen;
pub mod joblog;
pub mod machine;
pub mod machine_state;
pub mod materials;
pub mod model;
pub mod nest;
pub mod partgen;
#[cfg(feature = "desktop")]
pub mod platform;
pub mod preflight;
pub mod preview_png;
pub mod pulse;
pub mod resume;
pub mod svg_export;
pub mod testgen;
#[cfg(feature = "desktop")]
pub mod updater;
pub mod upload;
pub mod viewcache;
pub mod weld;
