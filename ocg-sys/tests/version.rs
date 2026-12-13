use ocg_sys::OCG_GetVersion;

#[test]
fn reports_api_11_0() {
    let (mut major, mut minor) = (0, 0);
    unsafe { OCG_GetVersion(&mut major, &mut minor) };
    assert_eq!((major, minor), (11, 0));
}
