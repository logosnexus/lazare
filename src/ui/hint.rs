//! One-line hints that go with a fatal error.
//!
//! A hint is advice, never a diagnosis: it is chosen from the error kind or a
//! stable fragment of the message and falls back to a generic pointer, so an
//! error always comes with a next step.

use std::io::ErrorKind;

/// Pointer used when nothing more specific applies.
pub(crate) const GENERIC: &str =
    "re-run with --debug for the full error chain; `lazare scan --help` lists every option";

/// The fragments of an error message that have a more specific hint.
const BY_MESSAGE: [(&str, &str); 7] = [
    (
        "is not empty",
        "pass an empty directory to -o, or --force to write into this one \
         (a --log-file inside -o also counts as content)",
    ),
    (
        "filesystem detection failed",
        "the image may hold no supported volume (FAT12/16/32, exFAT, NTFS, ext2/3/4, XFS); try --mode raw --no-fs, or inspect it \
         with `lazare info <image>`",
    ),
    (
        "requires at least one selected volume",
        "run `lazare info <image>` to see the volumes, then pick one with --partition",
    ),
    (
        "exceeds --max-memory",
        "raise --max-memory, or lower --threads and --chunk-size",
    ),
    (
        "use --force to replace it",
        "nothing was changed; add --force to replace the file, or choose another name",
    ),
    (
        "are the same file",
        "an image must go to a file other than its source; nothing was written",
    ),
    (
        "appeared during the copy",
        "another process created that file while the copy ran; the copy was discarded, so \
         re-run with a new name or --force",
    ),
];

/// Choose a hint for `err`.
pub(crate) fn hint_for(err: &anyhow::Error) -> &'static str {
    let text = format!("{err:#}");
    for (fragment, hint) in BY_MESSAGE {
        if text.contains(fragment) {
            return hint;
        }
    }
    let io_kind = err
        .chain()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
        .map(std::io::Error::kind);
    match io_kind {
        Some(ErrorKind::NotFound) => "check that the path exists and is spelled correctly",
        Some(ErrorKind::PermissionDenied) => {
            "check read permission on the image and write permission on the output directory"
        }
        Some(ErrorKind::StorageFull) => {
            "free space in the output directory, or choose another one with -o"
        }
        Some(ErrorKind::BrokenPipe) => "the reader of a pipe closed it; no data was lost on disk",
        _ => GENERIC,
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn message_fragments_pick_their_hint() {
        let err =
            anyhow::anyhow!("output directory 'x' is not empty (use --force to write anyway)");
        assert!(hint_for(&err).contains("--force"));
        let err = anyhow::anyhow!("--recover metadata requires at least one selected volume");
        assert!(hint_for(&err).contains("lazare info"));
    }

    #[test]
    fn the_io_kind_is_found_through_context() {
        let io = std::io::Error::from(ErrorKind::NotFound);
        let err = Err::<(), _>(io).context("cannot open 'x'").unwrap_err();
        assert!(hint_for(&err).contains("path exists"), "{}", hint_for(&err));
        let denied = Err::<(), _>(std::io::Error::from(ErrorKind::PermissionDenied))
            .context("cannot open 'x'")
            .unwrap_err();
        assert!(hint_for(&denied).contains("permission"));
    }

    #[test]
    fn image_errors_get_their_own_hints() {
        let err = anyhow::anyhow!("the output 'x.raw' exists; use --force to replace it");
        assert!(hint_for(&err).contains("--force"), "{}", hint_for(&err));
        let err = anyhow::anyhow!("the source 'a' and the destination 'a' are the same file");
        assert!(hint_for(&err).contains("other than its source"));
        let err = anyhow::anyhow!("the output 'x.raw' appeared during the copy");
        assert!(hint_for(&err).contains("discarded"));
    }

    #[test]
    fn everything_else_gets_the_generic_pointer() {
        let err = anyhow::anyhow!("something nobody predicted");
        assert_eq!(hint_for(&err), GENERIC);
        assert!(GENERIC.contains("--debug"));
    }
}
