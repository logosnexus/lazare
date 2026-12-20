#![no_main]
//! The PDF analyzer and, since D-238, its decode validator.
use lazare::signatures::{
    analyze_with_limits, validate_deep_detail, FileType, Need, PdfEofMode, ValidationLimits,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let limits = ValidationLimits::new(1 << 20);
    for mode in [PdfEofMode::First, PdfEofMode::Last, PdfEofMode::Smart] {
        for at_limit in [false, true] {
            if let Need::Analyzed(analysis) =
                analyze_with_limits(FileType::Pdf, data, at_limit, mode, limits)
            {
                let end = analysis.end.min(data.len());
                let _ = validate_deep_detail(FileType::Pdf, &data[..end], &analysis, limits);
            }
        }
    }
});
