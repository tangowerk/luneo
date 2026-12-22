//! Updates for luneo-beam receivers.
//!
//! beam-update keygen KEYFILE [PUBFILE]              new key pair; without PUBFILE the public key is printed
//! beam-update run|install --key KEYFILE ADDRESS[:PORT] [--kernel target/kernel8.img] [--config FILE]
//!
//! `run` starts the kernel until the next boot, `install` also writes it to the card.

use luneo_beam_proto::PORT;
use luneo_beam_update::{Action, SigningKey, Update};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() {
    if let Err(e) = run() {
        eprintln!("beam-update: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["keygen", key] => keygen(key, None),
        ["keygen", key, public] => keygen(key, Some(public)),
        ["run", ..] => send(Action::Run, &args[1..]),
        ["install", ..] => send(Action::Install, &args[1..]),
        _ => Err("usage: beam-update keygen KEYFILE [PUBFILE] | run|install --key KEYFILE ADDRESS [--kernel FILE] \
                  [--config FILE]"
            .into()),
    }
}

fn keygen(path: &str, public: Option<&str>) -> Result<()> {
    let mut seed = [0; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut seed)?;
    // Never replaces a key: receivers that know the old one could not be updated any more.
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    writeln!(file, "{}", hex(&seed))?;
    let text = hex(SigningKey::from_bytes(&seed).verifying_key().as_bytes());
    match public {
        Some(public) => std::fs::write(public, text + "\n")?,
        None => println!("{text}"),
    }
    Ok(())
}

fn send(action: Action, args: &[String]) -> Result<()> {
    let (mut address, mut key, mut config) = (None, None, None);
    let mut kernel = "target/kernel8.img".to_string();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().cloned().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--key" => key = Some(value()?),
            "--kernel" => kernel = value()?,
            "--config" => config = Some(value()?),
            _ if address.is_none() && !arg.starts_with('-') => address = Some(arg.clone()),
            _ => return Err(format!("unknown argument {arg}").into()),
        }
    }
    let address = address.ok_or("needs the receiver's address")?;
    let address = if address.contains(':') { address } else { format!("{address}:{PORT}") };
    let key = read_key(&key.ok_or("needs --key")?)?;
    let kernel = std::fs::read(&kernel).map_err(|e| format!("{kernel}: {e}"))?;
    let config = config.map(std::fs::read).transpose()?.unwrap_or_default();
    let build = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let update = Update { action, build, kernel: &kernel, config: &config };
    let mut package = vec![0; update.package_len()];
    update.write(&key, &mut package);
    Update::open(&package, &key.verifying_key()).map_err(|e| format!("the receiver would refuse this: {e:?}"))?;

    let to = address.to_socket_addrs()?.next().ok_or("unknown address")?;
    let mut stream = TcpStream::connect_timeout(&to, Duration::from_secs(5))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.write_all(&(package.len() as u32).to_le_bytes())?;
    stream.write_all(&package)?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    if !answer.starts_with("OK") {
        return Err(format!("receiver: {}", answer.trim()).into());
    }
    println!("{}", answer.trim());
    Ok(())
}

fn read_key(path: &str) -> Result<SigningKey> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let text = text.trim().as_bytes();
    let mut seed = [0; 32];
    if text.len() != 64 {
        return Err("not a key file".into());
    }
    for (to, pair) in seed.iter_mut().zip(text.chunks(2)) {
        *to = u8::from_str_radix(std::str::from_utf8(pair)?, 16)?;
    }
    Ok(SigningKey::from_bytes(&seed))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
