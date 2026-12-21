//! Windows USB capture is optional. Other platforms use installed playback destinations.
pub const NAME: &str = "Faderbird Mic";
pub enum Feed {}
pub struct Microphone {
    pub feed: std::sync::Arc<Feed>,
    pub endpoint: String,
}
pub fn installed() -> bool {
    false
}
pub fn setup(_: bool) -> anyhow::Result<()> {
    anyhow::bail!("USB driver setup is only available on Windows")
}
impl Microphone {
    pub fn attach(_: bool, _: Option<std::sync::Arc<Feed>>) -> anyhow::Result<Self> {
        anyhow::bail!("Select a playback device in Routing on this platform")
    }
}
