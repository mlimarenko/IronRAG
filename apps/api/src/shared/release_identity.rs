//! Canonical release identity of the running binary.
//!
//! The only build identity a process may report is the one baked into it from
//! the `APP_VERSION` build argument. The crate version is a fact about the
//! source tree, not about the deployed binary: reporting it makes a developer
//! build look like a release and destroys deployment traceability. It is
//! therefore never a fallback here, and there is no runtime environment
//! override that could label a binary with an identity it does not carry.
//!
//! `APP_VERSION` is an opaque build label. It may be a release tag, a commit or
//! a CI-supplied identifier; nothing in this module derives a commit SHA or a
//! pipeline from it. Each executable binds its compile-time label before it
//! calls library code. When the build carries no identity at
//! all, consumers report [`UNIDENTIFIED_LOCAL_BUILD`] or the bounded
//! [`BUILD_IDENTITY_UNIDENTIFIED`] state instead of inventing one.

use std::sync::OnceLock;

static BUILD: OnceLock<ReleaseIdentity> = OnceLock::new();

/// Expand in the binary crate so a new release label does not recompile the library.
#[macro_export]
macro_rules! bind_release_identity {
    () => {
        $crate::shared::release_identity::bind(option_env!("APP_VERSION"))
    };
}

#[doc(hidden)]
pub fn bind(baked: Option<&'static str>) {
    assert!(BUILD.set(ReleaseIdentity::resolve(baked)).is_ok(), "release identity already bound");
}

/// Reported when the binary carries no build identity, which is the case for
/// every plain `cargo build`. It is deliberately unparseable as a release so a
/// developer binary can never be mistaken for a deployed one. Image builds
/// cannot produce it: `apps/api/Dockerfile` refuses to compile without a
/// non-empty `APP_VERSION` build argument.
pub const UNIDENTIFIED_LOCAL_BUILD: &str = "unversioned-local-build";

/// OTEL resource attribute recording which release-identity state the binary
/// carries. Its value is bounded to [`BUILD_IDENTITY_IDENTIFIED`] or
/// [`BUILD_IDENTITY_UNIDENTIFIED`], never a free-form environment value.
pub const BUILD_IDENTITY_ATTRIBUTE: &str = "ironrag.build.identity";
/// [`BUILD_IDENTITY_ATTRIBUTE`] value for a build that carries an identity.
pub const BUILD_IDENTITY_IDENTIFIED: &str = "identified";
/// [`BUILD_IDENTITY_ATTRIBUTE`] value for a build without an identity.
pub const BUILD_IDENTITY_UNIDENTIFIED: &str = "unidentified";

/// Build identity baked into the process from the `APP_VERSION` build argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseIdentity {
    /// The build carried a non-empty `APP_VERSION`.
    Identified(&'static str),
    /// The build carried no identity; a deployment traceability gap.
    Unidentified,
}

impl ReleaseIdentity {
    /// Resolves a compile-time build argument into its identity.
    ///
    /// Consumers use [`Self::current`]; only the binary entry point binds a label.
    #[must_use]
    pub fn resolve(baked: Option<&'static str>) -> Self {
        let Some(version) = baked.map(str::trim).filter(|value| !value.is_empty()) else {
            return Self::Unidentified;
        };
        let version = version
            .strip_prefix('v')
            .filter(|release| semver::Version::parse(release).is_ok())
            .unwrap_or(version);
        Self::Identified(version)
    }

    /// Identity baked into the running binary.
    #[must_use]
    pub fn current() -> Self {
        BUILD.get().copied().unwrap_or(Self::Unidentified)
    }

    /// The identified release, or `None` when the build carries no identity.
    #[must_use]
    pub const fn version(self) -> Option<&'static str> {
        match self {
            Self::Identified(version) => Some(version),
            Self::Unidentified => None,
        }
    }

    /// The value `/v1/version` and `error.release` publish.
    ///
    /// A gap reports [`UNIDENTIFIED_LOCAL_BUILD`], never the crate version.
    /// The OTEL resource uses [`Self::version`] and [`Self::build_identity_label`]
    /// instead, so a gap carries no `service.version` at all.
    #[must_use]
    pub const fn reported_version(self) -> &'static str {
        match self {
            Self::Identified(version) => version,
            Self::Unidentified => UNIDENTIFIED_LOCAL_BUILD,
        }
    }

    /// Bounded [`BUILD_IDENTITY_ATTRIBUTE`] value for this identity.
    #[must_use]
    pub const fn build_identity_label(self) -> &'static str {
        match self {
            Self::Identified(_) => BUILD_IDENTITY_IDENTIFIED,
            Self::Unidentified => BUILD_IDENTITY_UNIDENTIFIED,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BUILD_IDENTITY_IDENTIFIED, BUILD_IDENTITY_UNIDENTIFIED, ReleaseIdentity,
        UNIDENTIFIED_LOCAL_BUILD,
    };

    #[test]
    fn baked_build_identity_is_reported_without_its_tag_prefix() {
        assert_eq!(ReleaseIdentity::resolve(Some("v0.6.0")).version(), Some("0.6.0"));
        assert_eq!(ReleaseIdentity::resolve(Some("0.6.0")).version(), Some("0.6.0"));
        assert_eq!(
            ReleaseIdentity::resolve(Some(" v0.6.5-rc.27346+build ")).version(),
            Some("0.6.5-rc.27346+build")
        );
        assert_eq!(
            ReleaseIdentity::resolve(Some("  stage-20260815T0000Z-7f3ab1c9  ")).version(),
            Some("stage-20260815T0000Z-7f3ab1c9")
        );
        assert_eq!(
            ReleaseIdentity::resolve(Some("v0.6.0")).build_identity_label(),
            BUILD_IDENTITY_IDENTIFIED
        );
    }

    #[test]
    fn opaque_build_labels_keep_their_leading_v() {
        for label in ["vision-build", "v", "vv", "vv0.6.0", "vdeadbeef", "v20261127"] {
            let identity = ReleaseIdentity::resolve(Some(label));
            assert_eq!(identity.version(), Some(label));
            assert_eq!(identity.reported_version(), label);
            assert_eq!(identity.build_identity_label(), BUILD_IDENTITY_IDENTIFIED);
        }
    }

    #[test]
    fn absent_build_identity_is_never_reported_as_the_crate_version() {
        let identity = ReleaseIdentity::resolve(None);
        assert_eq!(identity, ReleaseIdentity::Unidentified);
        assert_eq!(identity.version(), None);
        assert_eq!(identity.reported_version(), UNIDENTIFIED_LOCAL_BUILD);
        assert_eq!(identity.build_identity_label(), BUILD_IDENTITY_UNIDENTIFIED);
        assert_ne!(identity.reported_version(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn blank_build_argument_is_an_absent_identity() {
        for baked in [Some(""), Some("   ")] {
            let identity = ReleaseIdentity::resolve(baked);
            assert_eq!(identity, ReleaseIdentity::Unidentified);
            assert_eq!(identity.version(), None);
            assert_eq!(identity.reported_version(), UNIDENTIFIED_LOCAL_BUILD);
        }
    }
}
