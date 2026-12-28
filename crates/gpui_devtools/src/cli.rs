use std::{collections::HashSet, ffi::OsString, path::PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use gpui::{Pixels, Size, WindowAppearance, px, size};
use serde::{Deserialize, Serialize};

/// What the flags do.
pub const USAGE: &str = "\
Flags that run the app without a display:
  --gpui-snap FILE             write the window as a PNG
  --gpui-tree FILE             write the accessibility tree as JSON
  --gpui-a11y                  print an accessibility audit as JSON; errors exit with 1
  --gpui-script FILE           first run a list of {\"method\", \"params\"} requests
  --gpui-size WxH              resize the window, in logical pixels
  --gpui-scale S               device pixels for each logical pixel, 1 by default
  --gpui-appearance light|dark the system appearance the window sees
  --gpui-stories DIR           write every story in every variant, and nothing else
  --gpui-inspect-socket PATH   serve JSON-RPC 2.0 on a Unix socket, or on stdio if PATH is -
GPUI_HEADLESS_BACKEND picks what draws pixels: software, auto, hardware or noop.";

const PREFIX: &str = "--gpui-";

/// Whether the system is set to light or dark.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[allow(missing_docs, reason = "named after the appearances")]
pub enum Appearance {
    Light,
    Dark,
}

impl From<Appearance> for WindowAppearance {
    fn from(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Light => Self::Light,
            Appearance::Dark => Self::Dark,
        }
    }
}

/// Where to serve the inspector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Endpoint {
    /// Standard input and output.
    Stdio,
    /// A Unix domain socket at this path.
    Socket(PathBuf),
}

/// The `--gpui-*` flags of a command line, see [`USAGE`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CliOptions {
    /// Where to write the window as a PNG.
    pub snap: Option<PathBuf>,
    /// Where to write the accessibility tree.
    pub tree: Option<PathBuf>,
    /// Whether to print an accessibility audit.
    pub a11y: bool,
    /// Requests to run first.
    pub script: Option<PathBuf>,
    /// The size of the window in logical pixels.
    pub size: Option<Size<Pixels>>,
    /// Device pixels for each logical pixel.
    pub scale: Option<f32>,
    /// The system appearance.
    pub appearance: Option<Appearance>,
    /// Where to write the stories.
    pub stories: Option<PathBuf>,
    /// Where to serve the inspector.
    pub inspect: Option<Endpoint>,
}

impl CliOptions {
    /// Takes the `--gpui-*` flags out of `args`, which don't start with the name of the program,
    /// and returns them with what is left for the app. Returns `None` if there are none.
    ///
    /// Values follow their flag as the next argument or after `=`. Everything after `--` is left
    /// to the app.
    pub fn split(
        args: impl IntoIterator<Item = OsString>,
    ) -> Result<(Option<Self>, Vec<OsString>)> {
        let mut args = args.into_iter();
        let mut rest = Vec::new();
        let mut options = Self::default();
        let mut seen = HashSet::new();
        while let Some(arg) = args.next() {
            if arg == "--" {
                rest.push(arg);
                rest.extend(args);
                break;
            }
            if !arg.as_encoded_bytes().starts_with(PREFIX.as_bytes()) {
                rest.push(arg);
                continue;
            }
            let arg = arg
                .into_string()
                .map_err(|arg| anyhow::anyhow!("{} isn't UTF-8", arg.to_string_lossy()))?;
            let (flag, inline) = match arg.split_once('=') {
                Some((flag, value)) => (flag, Some(OsString::from(value))),
                None => (arg.as_str(), None),
            };
            ensure!(seen.insert(flag.to_owned()), "{flag} is given twice");
            if flag == "--gpui-a11y" {
                ensure!(inline.is_none(), "{flag} takes no value");
                options.a11y = true;
                continue;
            }
            let mut value = || {
                inline
                    .clone()
                    .or_else(|| args.next())
                    .filter(|value| !value.is_empty())
                    .with_context(|| format!("{flag} needs a value"))
            };
            match flag {
                "--gpui-snap" => options.snap = Some(value()?.into()),
                "--gpui-tree" => options.tree = Some(value()?.into()),
                "--gpui-script" => options.script = Some(value()?.into()),
                "--gpui-stories" => options.stories = Some(value()?.into()),
                "--gpui-size" => options.size = Some(parse_size(&text(flag, value()?)?)?),
                "--gpui-scale" => options.scale = Some(parse_scale(&text(flag, value()?)?)?),
                "--gpui-appearance" => {
                    options.appearance = Some(match text(flag, value()?)?.as_str() {
                        "light" => Appearance::Light,
                        "dark" => Appearance::Dark,
                        other => bail!("{flag} is {other:?}, but must be light or dark"),
                    });
                }
                "--gpui-inspect-socket" => {
                    let path = value()?;
                    options.inspect = Some(if path == "-" {
                        Endpoint::Stdio
                    } else {
                        Endpoint::Socket(path.into())
                    });
                }
                _ => bail!("unknown flag {flag}"),
            }
        }
        if seen.is_empty() {
            return Ok((None, rest));
        }
        ensure!(
            options.stories.is_none() || seen.len() == 1,
            "--gpui-stories can't be combined with other --gpui flags"
        );
        ensure!(
            !(options.a11y && options.inspect == Some(Endpoint::Stdio)),
            "--gpui-a11y and --gpui-inspect-socket - both write to standard output"
        );
        Ok((Some(options), rest))
    }
}

fn text(flag: &str, value: OsString) -> Result<String> {
    value
        .into_string()
        .map_err(|value| anyhow::anyhow!("{flag} is {value:?}, which isn't UTF-8"))
}

fn parse_size(text: &str) -> Result<Size<Pixels>> {
    let (width, height) = text
        .split_once('x')
        .and_then(|(width, height)| Some((width.parse().ok()?, height.parse().ok()?)))
        .with_context(|| format!("the size {text:?} isn't like 800x600"))?;
    window_size(width, height)
}

fn parse_scale(text: &str) -> Result<f32> {
    let scale = text
        .parse()
        .with_context(|| format!("the scale {text:?} isn't a number"))?;
    check_scale(scale)
}

/// The size of a window, if it is one that can be drawn.
pub(crate) fn window_size(width: f32, height: f32) -> Result<Size<Pixels>> {
    let sides = 1.0..=16384.0;
    ensure!(
        sides.contains(&width) && sides.contains(&height),
        "the size {width}x{height} must be between 1x1 and 16384x16384"
    );
    Ok(size(px(width), px(height)))
}

pub(crate) fn check_scale(scale: f32) -> Result<f32> {
    ensure!(
        (0.25..=8.0).contains(&scale),
        "the scale {scale} must be between 0.25 and 8"
    );
    Ok(scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(args: &[&str]) -> Result<(Option<CliOptions>, Vec<OsString>)> {
        CliOptions::split(args.iter().map(OsString::from))
    }

    fn message(args: &[&str]) -> String {
        split(args)
            .expect_err("the arguments are wrong")
            .to_string()
    }

    #[test]
    fn other_arguments_are_left_to_the_app() -> Result<()> {
        assert_eq!(
            split(&["open", "-v"])?,
            (None, vec!["open".into(), "-v".into()])
        );
        assert_eq!(
            split(&["--", "--gpui-a11y"])?,
            (None, vec!["--".into(), "--gpui-a11y".into()])
        );
        let (options, rest) = split(&["open", "--gpui-snap", "a.png", "file"])?;
        assert_eq!(rest, ["open", "file"]);
        assert_eq!(
            options.and_then(|options| options.snap),
            Some("a.png".into())
        );
        Ok(())
    }

    #[test]
    fn every_flag_is_read() -> Result<()> {
        let (options, rest) = split(&[
            "--gpui-snap=a=b.png",
            "--gpui-tree",
            "tree.json",
            "--gpui-a11y",
            "--gpui-script=steps.json",
            "--gpui-size",
            "800x600.5",
            "--gpui-scale=1.5",
            "--gpui-appearance",
            "dark",
            "--gpui-inspect-socket",
            "/run/app.sock",
        ])?;
        assert!(rest.is_empty());
        assert_eq!(
            options,
            Some(CliOptions {
                snap: Some("a=b.png".into()),
                tree: Some("tree.json".into()),
                a11y: true,
                script: Some("steps.json".into()),
                size: Some(size(px(800.), px(600.5))),
                scale: Some(1.5),
                appearance: Some(Appearance::Dark),
                stories: None,
                inspect: Some(Endpoint::Socket("/run/app.sock".into())),
            })
        );
        let (options, _) = split(&["--gpui-inspect-socket", "-"])?;
        assert_eq!(
            options.and_then(|options| options.inspect),
            Some(Endpoint::Stdio)
        );
        Ok(())
    }

    #[test]
    fn mistakes_are_refused() {
        assert_eq!(
            message(&["--gpui-snapshot", "a"]),
            "unknown flag --gpui-snapshot"
        );
        assert_eq!(message(&["--gpui-snap"]), "--gpui-snap needs a value");
        assert_eq!(message(&["--gpui-snap="]), "--gpui-snap needs a value");
        assert_eq!(message(&["--gpui-a11y=1"]), "--gpui-a11y takes no value");
        assert_eq!(
            message(&["--gpui-scale", "1", "--gpui-scale=2"]),
            "--gpui-scale is given twice"
        );
        for size in ["800", "0x600", "800x-1", "nanx600", "800xinf", "99999x1"] {
            assert!(message(&["--gpui-size", size]).contains("size"), "{size}");
        }
        for scale in ["0", "-1", "nan", "100", "two"] {
            assert!(
                message(&["--gpui-scale", scale]).contains("scale"),
                "{scale}"
            );
        }
        assert!(message(&["--gpui-appearance", "sepia"]).contains("light or dark"));
        assert!(message(&["--gpui-stories", "out", "--gpui-a11y"]).contains("combined"));
        assert!(
            message(&["--gpui-a11y", "--gpui-inspect-socket", "-"]).contains("standard output")
        );
    }
}
