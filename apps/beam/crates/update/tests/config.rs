use luneo_beam_update::{MAX_CONFIG, config};

#[test]
fn switches_the_kernel_and_back() {
    let from = include_bytes!("../../../boot/config.txt");
    assert_eq!((config::kernel(from), config::build(from)), (Some(0), 0));
    let mut b = [0; MAX_CONFIG];
    let len = config::make(from, 1, 1_797_963_224, None, &mut b).unwrap();
    assert_eq!((config::kernel(&b[..len]), config::build(&b[..len])), (Some(1), 1_797_963_224));
    // Padding, as on the card, goes away again.
    b[len..].fill(b'\n');
    let mut a = [0; MAX_CONFIG];
    let len = config::make(&b, 0, 7, None, &mut a).unwrap();
    assert_eq!(std::str::from_utf8(&a[..len]).unwrap(), format!("{}# build 7\n", std::str::from_utf8(from).unwrap()));
}

#[test]
fn refuses_what_would_not_start() {
    let mut out = [0; MAX_CONFIG];
    assert_eq!(config::make(b"arm_64bit=1\n", 0, 1, None, &mut out), None);
    assert_eq!(config::make(b"kernel=other.img\n", 0, 1, None, &mut out), None);
    let long = [b"kernel=kernel8.img\n".as_slice(), &[b'#'; MAX_CONFIG]].concat();
    assert_eq!(config::make(&long, 0, 1, None, &mut out).map(|len| &out[..len]), Some(b"kernel=kernel8.img\n# build 1\n".as_slice()));
    let long = [b"kernel=kernel8.img\n".as_slice(), &[b'x'; MAX_CONFIG]].concat();
    assert_eq!(config::make(&long, 0, 1, None, &mut out), None);
}

#[test]
fn sets_and_keeps_the_start_mode() {
    let from = include_bytes!("../../../boot/config.txt");
    assert_eq!(config::start(from), None);
    let (mut a, mut b) = ([0; MAX_CONFIG], [0; MAX_CONFIG]);
    let len = config::make(from, 1, u64::MAX, Some("576i50"), &mut a).unwrap();
    assert_eq!(config::start(&a[..len]), Some("576i50"));
    // No comments then, but every setting.
    let settings = |c: &[u8]| c.split(|&b| b == b'\n').filter(|l| !l.is_empty() && l[0] != b'#').count();
    assert_eq!(settings(&a[..len]), settings(from));
    let len = config::make(&a[..len], 0, 2, None, &mut b).unwrap();
    assert_eq!((config::start(&b[..len]), config::build(&b[..len])), (Some("576i50"), 2));
    let len = config::make(&b[..len], 0, 3, Some("480p60"), &mut a).unwrap();
    assert_eq!(config::start(&a[..len]), Some("480p60"));
    assert_eq!(std::str::from_utf8(&a[..len]).unwrap().matches("# start").count(), 1);
}
