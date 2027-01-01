use super::*;

#[test]
fn prefix_matching_compares_leading_ids() {
    assert!(prefix_of(&[1, 2], &[1, 2, 3]));
    assert!(prefix_of(&[1, 2], &[1, 2]));
    assert!(!prefix_of(&[1, 2], &[1, 3, 2]));
    assert!(!prefix_of(&[1, 2, 3], &[1, 2]));
}

#[test]
fn escape_kind_never_requests_flash_when_probe_lacks_support() {
    assert_eq!(
        escape_kind_for(
            4,
            2,
            SINGLE_STEPS_BEFORE_FLASH_ESCAPE,
            false,
            FlashBreakpoints::Auto
        ),
        None
    );
    assert_eq!(
        escape_kind_for(
            1,
            2,
            SINGLE_STEPS_BEFORE_FLASH_ESCAPE,
            false,
            FlashBreakpoints::Auto
        ),
        Some(BpKind::Hw)
    );
    assert_eq!(
        escape_kind_for(
            4,
            2,
            SINGLE_STEPS_BEFORE_FLASH_ESCAPE,
            true,
            FlashBreakpoints::Auto
        ),
        Some(BpKind::Flash)
    );
    assert_eq!(
        escape_kind_for(
            4,
            2,
            SINGLE_STEPS_BEFORE_FLASH_ESCAPE,
            true,
            FlashBreakpoints::Never
        ),
        None
    );
}
