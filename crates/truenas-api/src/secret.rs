//! The [`Secret`] type every secret-valued field of the generated types carries.

use expunge::Expunge;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

/// What [`Expunge::expunge`] leaves in place of the value.
pub const REDACTED: &str = "<redacted>";

/// A secret-valued string of the API: a password, a cloud credential, a private key, an API
/// key. `build.rs` gives every field listed in `secrets.toml` this type, so no generated type
/// or operation can print one through `Debug`.
///
/// `Debug` prints `<expunged>`; serde reads and writes the plain value, since the wire needs
/// it; the memory is zeroized on drop. Reading the value is a deliberate [`Secret::expose`].
#[derive(Clone, PartialEq, Eq, Expunge)]
pub struct Secret(#[expunge(as = Zeroizing::new(REDACTED.to_string()))] Zeroizing<String>);

impl Secret {
    /// Wrap a value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    /// The value itself. Every caller is a hand-off to where the secret must go: a request
    /// body, a Kubernetes Secret the user asked for; never a log or a message.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl From<String> for Secret {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for Secret {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.expose())
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::new)
    }
}
