//! Optional Linux package helper. A system administrator must independently
//! install and own this file and its policy. Never run the main CLI as root.
#[cfg(target_os = "linux")]
#[path = "root/linux.rs"]
mod linux;

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    linux::run()
}
#[cfg(not(target_os = "linux"))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("Linux only")
}
