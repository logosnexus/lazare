#![no_main]
//! The JPEG analyzer and, since D-238, its decode validator.
use lazare::signatures::{
    analyze_with_limits, validate_deep_detail, FileType, Need, PdfEofMode, ValidationLimits,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let limits = ValidationLimits::new(1 << 20);
    for at_limit in [false, true] {
        if let Need::Analyzed(analysis) =
            analyze_with_limits(FileType::Jpeg, data, at_limit, PdfEofMode::Smart, limits)
        {
            let end = analysis.end.min(data.len());
            let _ = validate_deep_detail(FileType::Jpeg, &data[..end], &analysis, limits);
        }
    }
});
