use luneo_beam_update::{MAX_CONFIG, config};

#[test]
fn switches_the_kernel_and_back() {
    let from = include_bytes!("../../../boot/config.txt");
    assert_eq!((config::kernel(from), config::build(from)), (Some(0), 0));
    let mut b = [0; MAX_CONFIG];
    let len = config::make(from, 1, 1_797_963_224, &mut b).unwrap();
    assert_eq!((config::kernel(&b[..len]), config::build(&b[..len])), (Some(1), 1_797_963_224));
    // Padding, as on the card, goes away again.
    b[len..].fill(b'\n');
    let mut a = [0; MAX_CONFIG];
    let len = config::make(&b, 0, 7, &mut a).unwrap();
    assert_eq!(std::str::from_utf8(&a[..len]).unwrap(), format!("{}# build 7\n", std::str::from_utf8(from).unwrap()));
}

#[test]
fn refuses_what_would_not_start() {
    let mut out = [0; MAX_CONFIG];
    assert_eq!(config::make(b"arm_64bit=1\n", 0, 1, &mut out), None);
    assert_eq!(config::make(b"kernel=other.img\n", 0, 1, &mut out), None);
    let long = [b"kernel=kernel8.img\n".as_slice(), &[b'#'; MAX_CONFIG]].concat();
    assert_eq!(config::make(&long, 0, 1, &mut out), None);
}
