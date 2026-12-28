use std::str::FromStr;

/// Which adapter draws headless windows and offscreen images.
///
/// `GPUI_HEADLESS_BACKEND` names one of these in lower case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadlessBackend {
    /// Mesa's CPU rasterizers only: Lavapipe, or llvmpipe through OpenGL. The same machine draws the
    /// same pixels with or without a GPU.
    Software,
    /// The best hardware adapter, or a software one if there is none that works.
    Auto,
    /// Hardware adapters only.
    Hardware,
    /// No adapter. No graphics driver is loaded and nothing is rasterized, while layout, scenes,
    /// hitboxes and accessibility trees are still produced.
    Noop,
}

impl HeadlessBackend {
    /// The environment variable that [`Self::from_env`] reads.
    pub const ENV: &str = "GPUI_HEADLESS_BACKEND";

    /// Returns the backend the environment names, or `None` if the variable is unset or empty.
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        match std::env::var_os(Self::ENV) {
            Some(value) if !value.is_empty() => value.to_string_lossy().parse().map(Some),
            _ => Ok(None),
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Software => "software",
            Self::Auto => "auto",
            Self::Hardware => "hardware",
            Self::Noop => "noop",
        }
    }

    pub(crate) fn accepts(self, device_type: wgpu::DeviceType) -> bool {
        let is_software = device_type == wgpu::DeviceType::Cpu;
        match self {
            Self::Software => is_software,
            Self::Auto => true,
            Self::Hardware => !is_software,
            Self::Noop => false,
        }
    }
}

impl FromStr for HeadlessBackend {
    type Err = anyhow::Error;

    fn from_str(name: &str) -> anyhow::Result<Self> {
        [Self::Software, Self::Auto, Self::Hardware, Self::Noop]
            .into_iter()
            .find(|backend| backend.name() == name)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "{} is {name:?}, but must be software, auto, hardware or noop",
                    Self::ENV
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_parse_exactly() -> anyhow::Result<()> {
        assert_eq!(
            "software".parse::<HeadlessBackend>()?,
            HeadlessBackend::Software
        );
        assert_eq!("auto".parse::<HeadlessBackend>()?, HeadlessBackend::Auto);
        assert_eq!(
            "hardware".parse::<HeadlessBackend>()?,
            HeadlessBackend::Hardware
        );
        assert_eq!("noop".parse::<HeadlessBackend>()?, HeadlessBackend::Noop);
        let error = "lavapipe"
            .parse::<HeadlessBackend>()
            .unwrap_err()
            .to_string();
        assert!(error.contains("GPUI_HEADLESS_BACKEND") && error.contains("lavapipe"));
        Ok(())
    }

    #[test]
    fn backends_accept_only_their_adapters() {
        use wgpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, Other, VirtualGpu};
        for hardware in [DiscreteGpu, IntegratedGpu, Other, VirtualGpu] {
            assert!(HeadlessBackend::Hardware.accepts(hardware));
            assert!(HeadlessBackend::Auto.accepts(hardware));
            assert!(!HeadlessBackend::Software.accepts(hardware));
            assert!(!HeadlessBackend::Noop.accepts(hardware));
        }
        assert!(HeadlessBackend::Software.accepts(Cpu));
        assert!(HeadlessBackend::Auto.accepts(Cpu));
        assert!(!HeadlessBackend::Hardware.accepts(Cpu));
        assert!(!HeadlessBackend::Noop.accepts(Cpu));
    }
}
