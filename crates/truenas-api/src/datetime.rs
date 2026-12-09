//! The middleware's datetime encoding.
//!
//! The dump types every timestamp as `format: date-time`, but the middleware's JSON encoder
//! writes them as `{"$date": <milliseconds since the epoch>}` (its MongoDB-style extended JSON)
//! and accepts that form back. This type reads both forms and writes the `$date` one.

use chrono::{TimeZone, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

/// A point in time as the API carries it. Derefs to the `chrono` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateTime(pub chrono::DateTime<Utc>);

impl From<chrono::DateTime<Utc>> for DateTime {
    fn from(t: chrono::DateTime<Utc>) -> Self {
        Self(t)
    }
}

impl std::ops::Deref for DateTime {
    type Target = chrono::DateTime<Utc>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Wire {
    Extended {
        #[serde(rename = "$date")]
        date: i64,
    },
    Rfc3339(String),
}

impl<'de> Deserialize<'de> for DateTime {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Wire::deserialize(deserializer)? {
            Wire::Extended { date } => Utc
                .timestamp_millis_opt(date)
                .single()
                .map(Self)
                .ok_or_else(|| D::Error::custom(format!("$date {date} is out of range"))),
            Wire::Rfc3339(s) => chrono::DateTime::parse_from_rfc3339(&s)
                .map(|t| Self(t.with_timezone(&Utc)))
                .map_err(D::Error::custom),
        }
    }
}

impl Serialize for DateTime {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Extended {
            #[serde(rename = "$date")]
            date: i64,
        }
        Extended {
            date: self.0.timestamp_millis(),
        }
        .serialize(serializer)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_both_encodings_and_writes_the_extended_one() {
        let ext: DateTime =
            serde_json::from_value(json!({ "$date": 1_733_700_000_000_i64 })).unwrap();
        let iso: DateTime = serde_json::from_value(json!("2024-12-08T23:20:00Z")).unwrap();
        assert_eq!(ext, iso);
        assert_eq!(
            serde_json::to_value(ext).unwrap(),
            json!({ "$date": 1_733_700_000_000_i64 })
        );
        assert!(serde_json::from_value::<DateTime>(json!("yesterday")).is_err());
        assert!(serde_json::from_value::<DateTime>(json!(12)).is_err());
    }
}
