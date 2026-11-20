//! UTC record timestamps in RFC 3339.
use serde::{Deserializer, Serializer};
use time::{OffsetDateTime, UtcDateTime, serde::rfc3339};

pub(crate) fn serialize<S: Serializer>(at: &UtcDateTime, serializer: S) -> Result<S::Ok, S::Error> {
    rfc3339::serialize(&OffsetDateTime::from(*at), serializer)
}

pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<UtcDateTime, D::Error> {
    rfc3339::deserialize(d).map(Into::into)
}

pub(crate) mod option {
    use super::{Deserializer, OffsetDateTime, Serializer, UtcDateTime, rfc3339};

    #[allow(clippy::ref_option)] // serde passes the field by reference.
    pub(crate) fn serialize<S: Serializer>(
        at: &Option<UtcDateTime>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        rfc3339::option::serialize(&at.map(OffsetDateTime::from), s)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<UtcDateTime>, D::Error> {
        rfc3339::option::deserialize(d).map(|at| at.map(Into::into))
    }
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};
    use serde_json::json;
    use time::UtcDateTime;

    #[derive(Serialize, Deserialize)]
    struct Record {
        #[serde(with = "super")]
        at: UtcDateTime,
        #[serde(default, with = "super::option")]
        expires: Option<UtcDateTime>,
    }

    #[test]
    fn utc_record_precision_and_optional_timestamps() {
        for fraction in ["", ".12", ".1234", ".123456789"] {
            let incoming = format!("2026-11-19T01:02:03{fraction}+09:00");
            let utc = format!("2026-11-18T16:02:03{fraction}Z");
            let row: Record =
                serde_json::from_value(json!({"at": incoming, "expires": incoming})).unwrap();
            assert_eq!(
                serde_json::to_value(row).unwrap(),
                json!({"at": utc, "expires": utc})
            );
            let absent: Record = serde_json::from_value(json!({"at": utc})).unwrap();
            assert_eq!(
                serde_json::to_value(absent).unwrap(),
                json!({"at": utc, "expires": null})
            );
        }
    }
}
