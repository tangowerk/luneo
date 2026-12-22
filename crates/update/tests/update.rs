use luneo_beam_update::{Action, Error, HEADER, MAX_CONFIG, SigningKey, Update};

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn package(update: &Update, key: &SigningKey) -> Vec<u8> {
    let mut out = vec![0; update.package_len()];
    update.write(key, &mut out);
    out
}

const UPDATE: Update = Update { action: Action::Install, build: 0x1234_5678_9ABC, start: Some(7), kernel: &[7; 1000], config: b"a=1\n" };

#[test]
fn round_trip() {
    let p = package(&UPDATE, &key(1));
    assert_eq!(Update::open(&p, &key(1).verifying_key()), Ok(UPDATE));
    let run = Update { action: Action::Run, start: None, config: b"", ..UPDATE };
    assert_eq!(Update::open(&package(&run, &key(1)), &key(1).verifying_key()), Ok(run));
}

#[test]
fn refuses_changes_and_other_keys() {
    let good = package(&UPDATE, &key(1));
    let public = key(1).verifying_key();
    assert_eq!(Update::open(&good, &key(2).verifying_key()), Err(Error::Signature));
    for at in (0..HEADER).chain((HEADER..good.len()).step_by(7)) {
        let mut bad = good.clone();
        bad[at] ^= 1;
        assert!(Update::open(&bad, &public).is_err(), "change at {at}");
    }
    for len in (0..HEADER + 65).chain((HEADER..good.len()).step_by(7)) {
        assert!(Update::open(&good[..len], &public).is_err(), "cut at {len}");
    }
    let mut long = good.clone();
    long.push(0);
    assert!(Update::open(&long, &public).is_err());
}

#[test]
fn refuses_wrong_lengths_even_when_signed() {
    let public = key(1).verifying_key();
    let empty = Update { kernel: b"", ..UPDATE };
    assert_eq!(Update::open(&package(&empty, &key(1)), &public), Err(Error::Layout));
    let config = [b'x'; MAX_CONFIG + 1];
    let large = Update { config: &config, ..UPDATE };
    assert_eq!(Update::open(&package(&large, &key(1)), &public), Err(Error::Layout));
    assert_eq!(HEADER % 16, 0);
}
