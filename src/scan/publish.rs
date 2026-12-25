//! D-805: carved files are written while the carve goes on, so that a stop
//! keeps what was written before it.
//!
//! A written file is never taken back. Files that a later stage may still
//! change wait until all of them are carved: truncated ones, which must not
//! take the place of complete ones under `--max-output`, and those that
//! `--recover fragments`, `images` or `index` may replace by a joined file.

use super::*;
use std::borrow::Cow;

/// Which carved files a join may still replace.
struct JoinHeads<'a> {
    source: &'a dyn ImageSource,
    volumes: &'a [FsInfo],
    opts: &'a ScanOptions,
    stop: &'a Stop,
    /// What the carves say about their heads, for the fragment stage.
    signs: SignsByHead,
}

impl JoinHeads<'_> {
    /// Whether the fragment, image or index stage may put a joined file in
    /// the place of `file`. "Yes" only makes the file wait.
    fn may_replace(&mut self, file: &CarvedData) -> bool {
        let (offset, kind) = (file.candidate.offset, file.candidate.kind);
        let starts_cluster =
            volume_at(self.volumes, offset).is_some_and(|fs| is_cluster_boundary(offset, fs));
        if !starts_cluster {
            return false;
        }
        if self.opts.index_reassembly && reassemble::KINDS.contains(&kind) {
            return true;
        }
        if !self.opts.fragment_recovery {
            return false;
        }
        let image = matches!(kind, FileType::Jpeg | FileType::Png);
        // The chunk checksums of a verified PNG leave no gap to join across.
        let unproven_png = kind == FileType::Png
            && self.opts.validate == ValidationMode::Decode
            && file.validity != Validity::Verified;
        if (self.opts.image_reassembly && image) || unproven_png {
            return true;
        }
        let signs = head_signs(self.source, self.volumes, file, self.stop);
        self.signs.insert((offset, kind), signs);
        signs.needs_probe
    }
}

/// The unreadable regions known so far, ready for lookups. A file is decided
/// after all its bytes were read, so the log then holds every region in it.
struct KnownRegions<'a> {
    log: &'a RegionLog,
    index: UnreadableIndex,
    /// Length and last entry of the log when `index` was made: the log only
    /// ever grows at its end.
    state: (usize, u64, u64),
}

impl<'a> KnownRegions<'a> {
    fn new(log: &'a RegionLog) -> Self {
        Self {
            log,
            index: UnreadableIndex::new(&[]),
            state: (0, 0, 0),
        }
    }

    /// The region that `file` holds bytes of, if any.
    fn within(&self, file: &CarvedData) -> Option<&UnreadableRegion> {
        // Most images can be read throughout.
        (self.state.0 > 0).then(|| self.index.within(file))?
    }

    fn refresh(&mut self) {
        let Ok(log) = self.log.lock() else {
            return;
        };
        let Some(last) = log.last() else {
            return;
        };
        let state = (log.len(), last.offset, last.len);
        if state != self.state {
            self.index = UnreadableIndex::new(&log);
            self.state = state;
        }
    }
}

/// A file that the filter kept. Its place in the list is its number.
struct Place {
    offset: u64,
    kind: FileType,
    /// The start of its digest, once the writer has it.
    given: Option<u64>,
}

impl Place {
    fn is_of(&self, file: &CarvedData) -> bool {
        self.offset == file.candidate.offset && self.kind == file.candidate.kind
    }
}

fn digest_start(file: &CarvedData) -> u64 {
    file.sha256
        .get(..16)
        .and_then(|start| u64::from_str_radix(start, 16).ok())
        .unwrap_or(0)
}

/// Numbers the kept files and writes them: complete ones as soon as nothing
/// can change them, the others in [`Self::finish`].
pub(super) struct Publisher<'a> {
    writer: FileWriter<'a>,
    joins: JoinHeads<'a>,
    regions: KnownRegions<'a>,
    /// `--on-read-error skip`: files with unreadable bytes are not written.
    skip_unreadable: bool,
    /// In image order.
    places: Vec<Place>,
}

impl<'a> Publisher<'a> {
    pub(super) fn new(ctx: WriteCtx<'a>, regions: &'a RegionLog, skip_unreadable: bool) -> Self {
        Self {
            writer: FileWriter::new(ctx),
            joins: JoinHeads {
                source: ctx.source,
                volumes: ctx.volumes,
                opts: ctx.opts,
                stop: ctx.stop,
                signs: SignsByHead::new(),
            },
            regions: KnownRegions::new(regions),
            skip_unreadable,
            places: Vec::new(),
        }
    }

    /// Number the files that the filter has just decided to keep and write
    /// those that are final.
    pub(super) fn take<'d>(
        &mut self,
        files: impl Iterator<Item = &'d CarvedData>,
        stats: &mut ScanStats,
    ) {
        self.regions.refresh();
        let mut ready: Vec<(u64, Cow<'d, CarvedData>)> = Vec::new();
        for file in files {
            let region = self.regions.within(file);
            if region.is_some() && self.skip_unreadable {
                // It is dropped, and counted, after the join stages.
                continue;
            }
            let wait = !is_whole(file) || self.joins.may_replace(file);
            self.places.push(Place {
                offset: file.candidate.offset,
                kind: file.candidate.kind,
                given: (!wait).then(|| digest_start(file)),
            });
            if wait {
                continue;
            }
            let mut file = Cow::Borrowed(file);
            if let Some(region) = region {
                flag_unreadable(file.to_mut(), region);
            }
            ready.push((self.places.len() as u64, file));
        }
        if !ready.is_empty() {
            let files = ready.iter().map(|(seq, file)| (*seq, file.as_ref()));
            self.writer.write(files, stats);
        }
    }

    /// What the carves say about their heads, for the fragment stage.
    pub(super) fn head_signs(&self) -> &SignsByHead {
        &self.joins.signs
    }

    /// Whether the writer has this file already.
    pub(super) fn has(&self, file: &CarvedData) -> bool {
        self.place(file)
            .is_some_and(|(_, place)| place.given == Some(digest_start(file)))
    }

    /// The number and the place of the file kept at this header.
    fn place(&self, file: &CarvedData) -> Option<(u64, &Place)> {
        let first = self
            .places
            .partition_point(|place| place.offset < file.candidate.offset);
        let same_offset = self
            .places
            .iter()
            .enumerate()
            .skip(first)
            .take_while(|(_, place)| place.offset == file.candidate.offset);
        let mut found = same_offset.filter(|(_, place)| place.is_of(file));
        found.next().map(|(index, place)| (index as u64 + 1, place))
    }

    /// The files of the final list that the writer does not have yet, with
    /// their numbers. A joined file takes the number of the carve it
    /// replaces; one where no file was carved, and a custom signature's, is
    /// numbered after the others.
    fn rest<'d>(&self, kept: &'d [CarvedData]) -> Vec<(u64, &'d CarvedData)> {
        let mut last = self.places.len() as u64;
        let mut rest = Vec::new();
        for file in kept {
            let number = match self.place(file) {
                Some((number, place)) => match place.given {
                    None => number,
                    Some(digest) if digest == digest_start(file) => continue,
                    // Not expected: a join of a file that was not to wait.
                    // Both are kept.
                    Some(_) => {
                        last += 1;
                        last
                    }
                },
                None => {
                    last += 1;
                    last
                }
            };
            rest.push((number, file));
        }
        rest
    }

    /// Write what is left of the final list, complete files first, and close
    /// the output: statistics, warnings and the manifest. The `--metadata`
    /// hint (D-151) is decided here because only here are the final list and
    /// the volumes both in hand.
    pub(super) fn finish(
        mut self,
        kept: &[CarvedData],
        stats: &mut ScanStats,
        warnings: &mut Vec<Warning>,
    ) -> Vec<CarvedFile> {
        let ctx = self.writer.ctx;
        warnings.extend(extent_end_hint(kept, ctx.opts, ctx.volumes));
        let rest = write_order(self.rest(kept));
        if !rest.is_empty() {
            crate::ui::info(format_args!("writing {} file(s)", rest.len()));
        }
        let status = crate::ui::status(crate::ui::PhaseSpec {
            label: "Writing",
            unit: crate::ui::Unit::Items,
            total: rest.len() as u64,
            hits_label: None,
        });
        self.writer.write(
            rest.into_iter().enumerate().map(|(done, file)| {
                status.update_status(done as u64, 0);
                file
            }),
            stats,
        );
        drop(status);
        let files = self.writer.close(stats, warnings);
        write_scan_manifest(ctx, &files, warnings);
        files
    }

    /// The files in place when an error ends the scan; no more are written.
    /// Without any, the directory stays empty for the next attempt.
    pub(super) fn abandon(
        self,
        stats: &mut ScanStats,
        warnings: &mut Vec<Warning>,
    ) -> Vec<CarvedFile> {
        let ctx = self.writer.ctx;
        let files = self.writer.close(stats, warnings);
        if !files.is_empty() {
            write_scan_manifest(ctx, &files, warnings);
        }
        files
    }
}
