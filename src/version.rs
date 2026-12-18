pub(crate) const VERSION: &str = match option_env!("HEARTWIRE_VERSION") {
    Some(version) => version,
    None => "dev",
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Channel {
    Dev,
    Beta,
    Release,
}

impl Channel {
    pub(crate) fn parse(text: Option<&str>) -> Channel {
        match text.map(str::trim) {
            Some(label) if label.eq_ignore_ascii_case("release") => Channel::Release,
            Some(label) if label.eq_ignore_ascii_case("beta") => Channel::Beta,
            _ => Channel::Dev,
        }
    }

    pub(crate) fn current() -> Channel {
        Channel::parse(option_env!("HEARTWIRE_CHANNEL"))
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Channel::Dev => "dev",
            Channel::Beta => "beta",
            Channel::Release => "release",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Channel;

    #[test]
    fn channels() {
        assert_eq!(Channel::parse(Some("release")), Channel::Release);
        assert_eq!(Channel::parse(Some("Beta")), Channel::Beta);
        assert_eq!(Channel::parse(Some("")), Channel::Dev);
        assert_eq!(Channel::parse(None), Channel::Dev);
    }
}
