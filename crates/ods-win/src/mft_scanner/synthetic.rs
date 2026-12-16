//! A scanner over an in-process stream of [`WireRecord`]s, for measurements without the helper
//! (no UAC, no pipe): the records go through exactly the same mapping layer as helper records.

use ods_core::model::{OptionalColumns, VolumeInfo};
use ods_core::scan::{
    CancelToken, ScanError, ScanOutcome, ScanProgress, ScanRoot, ScanSink, Scanner,
};
use ods_ipc::WireRecord;

use super::ingest::Ingest;

/// Produces the record stream of one scan (called once per [`Scanner::scan`]).
pub type RecordSource = Box<dyn Fn() -> Box<dyn Iterator<Item = WireRecord>> + Send + Sync>;

/// Scanner that maps a generated record stream like [`super::MftScanner`] maps helper records.
pub struct RecordStreamScanner {
    volume: VolumeInfo,
    source: RecordSource,
}

impl std::fmt::Debug for RecordStreamScanner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordStreamScanner")
            .field("volume", &self.volume)
            .finish_non_exhaustive()
    }
}

impl RecordStreamScanner {
    /// A scanner of `volume` whose records come from `source`. The stream must contain the
    /// root directory record (record 5).
    pub fn new(volume: VolumeInfo, source: RecordSource) -> Self {
        Self { volume, source }
    }
}

impl Scanner for RecordStreamScanner {
    fn volume(&self) -> &VolumeInfo {
        &self.volume
    }

    fn columns(&self) -> OptionalColumns {
        OptionalColumns {
            fs_id: self.volume.fs_id_stable,
            link_count: true,
            streams: true,
        }
    }

    fn scan(
        &self,
        _root: &ScanRoot,
        sink: &dyn ScanSink,
        progress: &ScanProgress,
        cancel: &CancelToken,
    ) -> Result<ScanOutcome, ScanError> {
        let mut ingest = Ingest::new(sink, progress, self.volume.fs_id_stable);
        for (i, r) in (self.source)().enumerate() {
            if i % 4096 == 0 {
                cancel.check()?;
            }
            ingest.record(&r)?;
        }
        cancel.check()?;
        if !ingest.root_seen() {
            return Err(ScanError::Protocol(
                "record stream has no root record".into(),
            ));
        }
        ingest.finish()
    }
}
