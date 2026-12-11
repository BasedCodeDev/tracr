#![cfg(windows)]
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    os::windows::ffi::OsStrExt,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use uds_windows::UnixStream;

fn call(stream: &mut UnixStream, request: Value) -> Value {
    let bytes = serde_json::to_vec(&request).unwrap();
    stream
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(&bytes).unwrap();
    let mut len = [0; 4];
    stream.read_exact(&mut len).unwrap();
    let mut bytes = vec![0; u32::from_be_bytes(len) as usize];
    stream.read_exact(&mut bytes).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[test]
fn native_host_launches_a_conpty_process() {
    let temp = tempfile::Builder::new()
        .prefix("tracr host ")
        .tempdir()
        .unwrap();
    let socket = temp.path().join("tracr/runtime/terminals.sock");
    let mut host = Command::new(env!("CARGO_BIN_EXE_tracr"))
        .arg("--terminal-host-internal")
        .env("XDG_RUNTIME_DIR", temp.path())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        match UnixStream::connect(&socket) {
            Ok(stream) => break stream,
            Err(error) if Instant::now() >= deadline => panic!("host connect: {error}"),
            Err(_) => {
                assert!(host.try_wait().unwrap().is_none());
                thread::sleep(Duration::from_millis(20));
            }
        }
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(call(&mut stream, json!({"Hello":8})), json!("Ok"));
    let wide = |value: &std::ffi::OsStr| {
        value
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>()
    };
    let shell = std::env::var_os("ComSpec").unwrap();
    let marker = temp.path().join("child-output.txt");
    let reply = call(
        &mut stream,
        json!({"Launch":{
            "command":{"executable":wide(&shell),"cwd":wide(temp.path().as_os_str()),
                "args":(["/D","/C","echo conpty>child-output.txt"].map(|v|wide(Path::new(v).as_os_str()))),
                "env":std::env::vars_os().map(|(k,v)|(wide(&k),wide(&v))).collect::<Vec<_>>()},
            "key":null,"title":"Windows smoke","size":[24,80],"preview":false,
            "only_if_empty":false,"observe_existing":false
        }}),
    );
    assert!(reply.get("Launched").is_some(), "{reply}");
    while !marker.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(std::fs::read_to_string(marker).unwrap().trim(), "conpty");
    drop(stream);
    assert!(host.wait().unwrap().success());
}
