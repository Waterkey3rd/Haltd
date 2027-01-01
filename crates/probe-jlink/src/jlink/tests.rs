use super::*;

#[test]
fn register_names_parse() {
    assert_eq!(parse_register_name("R0"), Some(Reg::R(0)));
    assert_eq!(parse_register_name("R13 (SP)"), Some(Reg::SP));
    assert_eq!(parse_register_name("R15 (PC)"), Some(Reg::PC));
    assert_eq!(parse_register_name("XPSR"), Some(Reg::Xpsr));
    assert_eq!(parse_register_name("FPS31"), Some(Reg::S(31)));
    assert_eq!(parse_register_name("FPSCR"), Some(Reg::Fpscr));
    assert_eq!(parse_register_name("CycleCnt"), None);
    assert_eq!(parse_register_name("R16"), None);
}

#[test]
fn dll_version_formats_like_segger() {
    assert_eq!(format_dll_version(98000), "9.80");
    assert_eq!(format_dll_version(98002), "9.80b");
}

#[test]
fn transfer_accepts_bytes_or_items_only() {
    assert!(check_transfer(0, 8, AccessWidth::U32, 8).is_ok());
    assert!(check_transfer(0, 8, AccessWidth::U32, 2).is_ok());
    assert!(check_transfer(0, 8, AccessWidth::U32, 1).is_err());
    assert!(check_transfer(0, 8, AccessWidth::U32, -1).is_err());
    assert!(check_transfer(0, 8, AccessWidth::Auto, 8).is_ok());
}

#[test]
fn capabilities_decode_by_bit() {
    assert_eq!(cap_names(1 << 23), vec!["SWO".to_owned()]);
}
