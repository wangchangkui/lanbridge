//! Pure-Rust cross-platform desktop perception, input, hook, OCR, and safety primitives
//! (adapted from SkyShot under the MIT License for LanBridge's hybrid computer-use engine).
//!
//! Provides native accessibility perception (Windows UIA + Chromium MSAA wake-up, macOS AXUIElement,
//! Linux AT-SPI), pure-Rust WinRT `Windows.Media.Ocr`, multi-monitor enumeration & capture,
//! cubic Bézier + minimum-jerk mouse trajectories, physical mouse-yield & double-Esc hooks,
//! and code-level safety checks.

pub mod action;
pub mod apps;
pub mod capture;
pub mod eyes;
pub mod gate;
pub mod hands;
pub mod hooks;
pub mod ocr;
pub mod pointer_fx;
pub mod safety;
pub mod sys;
pub mod win;
