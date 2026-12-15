use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use terminal_application::archive::{
    ArchiveId, Component, Digest, Error, ObjectKey, ObjectRef, Result, SegmentMeta, SeriesIdentity,
    Window, MAX_DOCUMENT_BYTES, MAX_MANIFEST_PAGES, MAX_PAGE_ENTRIES, MAX_SEGMENT_BYTES,
};

pub(crate) const VERSION: u32 = 1;
pub(crate) const CODEC: &str = "sqlite-history-v1";

pub(crate) fn hash(bytes: &[u8]) -> Digest {
    Digest(Sha256::digest(bytes).into())
}

pub(crate) fn hex(value: Digest) -> String {
    hex::encode(value.0)
}

pub(crate) fn digest(value: &str) -> Result<Digest> {
    let mut bytes = [0; 32];
    if !value
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(Error::Integrity);
    }
    hex::decode_to_slice(value, &mut bytes).map_err(|_| Error::Integrity)?;
    Ok(Digest(bytes))
}

pub(crate) fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(value).map_err(|_| Error::Integrity)?;
    if bytes.len() as u64 > MAX_DOCUMENT_BYTES {
        return Err(Error::Limit);
    }
    Ok(bytes)
}

pub(crate) fn decode<T: Serialize + for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T> {
    if bytes.len() as u64 > MAX_DOCUMENT_BYTES {
        return Err(Error::Limit);
    }
    let value = serde_json::from_slice(bytes).map_err(|_| Error::Integrity)?;
    if encode(&value)? != bytes {
        return Err(Error::Integrity);
    }
    Ok(value)
}

pub(crate) fn manifest_name(generation: u64, hash: Digest) -> String {
    format!("{generation:020}-{}.json", hex(hash))
}

pub(crate) fn manifest_key(name: &str) -> Result<ObjectKey> {
    let (generation, hash) = name
        .strip_suffix(".json")
        .and_then(|name| name.split_once('-'))
        .ok_or(Error::Integrity)?;
    let generation = generation.parse::<u64>().map_err(|_| Error::Integrity)?;
    let hash = digest(hash)?;
    if generation == 0 || name != manifest_name(generation, hash) {
        return Err(Error::Integrity);
    }
    Ok(ObjectKey::Manifest { generation, hash })
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reference {
    sha256: String,
    encoded_bytes: u64,
}

impl Reference {
    pub(crate) fn new(object: ObjectRef) -> Self {
        Self {
            sha256: hex(object.hash),
            encoded_bytes: object.encoded_bytes,
        }
    }

    pub(crate) fn for_bytes(bytes: &[u8]) -> Self {
        Self::new(ObjectRef {
            hash: hash(bytes),
            encoded_bytes: bytes.len() as u64,
        })
    }

    pub(crate) fn object(&self, limit: u64) -> Result<ObjectRef> {
        if !(1..=limit).contains(&self.encoded_bytes) {
            return Err(Error::Limit);
        }
        Ok(ObjectRef {
            hash: digest(&self.sha256)?,
            encoded_bytes: self.encoded_bytes,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Range {
    from_ms: i64,
    to_ms: i64,
}

impl From<Window> for Range {
    fn from(value: Window) -> Self {
        Self {
            from_ms: value.from_ms,
            to_ms: value.to_ms,
        }
    }
}

impl TryFrom<Range> for Window {
    type Error = Error;

    fn try_from(value: Range) -> Result<Self> {
        let window = Self {
            from_ms: value.from_ms,
            to_ms: value.to_ms,
        };
        window.validate()?;
        Ok(window)
    }
}

macro_rules! wire_identity {
    ($($text:ident),+ $(,)?) => {
        #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Series {
            $( $text: String, )+
            route_epoch: u64,
            scale: u8,
        }

        impl From<&SeriesIdentity> for Series {
            fn from(value: &SeriesIdentity) -> Self {
                Self {
                    $( $text: value.$text.as_str().to_owned(), )+
                    route_epoch: value.route_epoch,
                    scale: value.scale,
                }
            }
        }

        impl TryFrom<&Series> for SeriesIdentity {
            type Error = Error;

            fn try_from(value: &Series) -> Result<Self> {
                Ok(Self {
                    $( $text: Component::new(&value.$text)?, )+
                    route_epoch: value.route_epoch,
                    scale: value.scale,
                })
            }
        }
    };
}

wire_identity! {
    id, venue, board, product, provider, channel, resolution, price_basis, adjustment, units,
    calendar_revision, normalizer_revision,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Meta {
    series: Series,
    range: Range,
    records: u32,
    finalised: bool,
    gaps: Vec<Range>,
    revision: u32,
    supersedes: Option<String>,
}

impl From<&SegmentMeta> for Meta {
    fn from(value: &SegmentMeta) -> Self {
        Self {
            series: (&value.series).into(),
            range: value.range.into(),
            records: value.records,
            finalised: value.finalised,
            gaps: value.gaps.iter().copied().map(Into::into).collect(),
            revision: value.revision,
            supersedes: value.supersedes.map(hex),
        }
    }
}

impl TryFrom<&Meta> for SegmentMeta {
    type Error = Error;

    fn try_from(value: &Meta) -> Result<Self> {
        let meta = Self {
            series: (&value.series).try_into()?,
            range: value.range.try_into()?,
            records: value.records,
            finalised: value.finalised,
            gaps: value
                .gaps
                .iter()
                .copied()
                .map(TryInto::try_into)
                .collect::<Result<_>>()?,
            revision: value.revision,
            supersedes: value.supersedes.as_deref().map(digest).transpose()?,
        };
        meta.validate()?;
        Ok(meta)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub object: Reference,
    pub meta: Meta,
}

impl Entry {
    pub(crate) fn checked(&self) -> Result<(ObjectRef, SegmentMeta)> {
        let object = self.object.object(MAX_SEGMENT_BYTES)?;
        let meta = SegmentMeta::try_from(&self.meta)?;
        if meta.supersedes == Some(object.hash) {
            return Err(Error::Integrity);
        }
        Ok((object, meta))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Page {
    schema: u32,
    pub entries: Vec<Entry>,
}

impl Page {
    pub(crate) fn new(entries: Vec<Entry>) -> Self {
        Self {
            schema: VERSION,
            entries,
        }
    }

    pub(crate) fn checked(&self) -> Result<Vec<(ObjectRef, SegmentMeta)>> {
        if self.schema != VERSION || !(1..=MAX_PAGE_ENTRIES).contains(&self.entries.len()) {
            return Err(Error::Integrity);
        }
        let entries = self
            .entries
            .iter()
            .map(Entry::checked)
            .collect::<Result<Vec<_>>>()?;
        if entries
            .windows(2)
            .any(|pair| pair[0].0.hash >= pair[1].0.hash)
        {
            return Err(Error::Integrity);
        }
        Ok(entries)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageRef {
    pub object: Reference,
    pub range: Range,
}

impl PageRef {
    pub(crate) fn new(page: &Page, bytes: &[u8]) -> Result<Self> {
        let entries = page.checked()?;
        let from_ms = entries
            .iter()
            .map(|(_, m)| m.range.from_ms)
            .min()
            .ok_or(Error::Integrity)?;
        let to_ms = entries
            .iter()
            .map(|(_, m)| m.range.to_ms)
            .max()
            .ok_or(Error::Integrity)?;
        Ok(Self {
            object: Reference::for_bytes(bytes),
            range: Range { from_ms, to_ms },
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    schema: u32,
    codec: String,
    time_semantics: String,
    account: String,
    dataset: String,
    pub generation: u64,
    pub pages: Vec<PageRef>,
}

impl Manifest {
    pub(crate) fn new(id: &ArchiveId, generation: u64, pages: Vec<PageRef>) -> Self {
        Self {
            schema: VERSION,
            codec: CODEC.to_owned(),
            time_semantics: "utc-epoch-ms:event/received/available-null-unknown".to_owned(),
            account: id.account.as_str().to_owned(),
            dataset: id.dataset.as_str().to_owned(),
            generation,
            pages,
        }
    }

    pub(crate) fn check(&self, id: &ArchiveId, generation: u64) -> Result<()> {
        if self.account != id.account.as_str() || self.dataset != id.dataset.as_str() {
            return Err(Error::WrongAccount);
        }
        if generation == 0
            || !(1..=MAX_MANIFEST_PAGES).contains(&self.pages.len())
            || *self != Self::new(id, generation, self.pages.clone())
        {
            return Err(Error::Integrity);
        }
        let mut seen = std::collections::HashSet::new();
        for page in &self.pages {
            let _: Window = page.range.try_into()?;
            if !seen.insert(page.object.object(MAX_DOCUMENT_BYTES)?.hash) {
                return Err(Error::Integrity);
            }
        }
        Ok(())
    }
}
