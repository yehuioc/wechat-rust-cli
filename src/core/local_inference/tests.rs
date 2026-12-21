use super::*;
use crate::core::reply::{completed_answer, request_model_checked};
use std::os::windows::io::AsRawHandle;
use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::WaitForSingleObject,
};

#[test]
fn cancelled_or_expired_requests_do_not_start_a_model() {
    let (tx, rx) = watch::channel(true);
    assert_eq!(acquire(Some(&rx)).err().unwrap().code, "E_MODEL_CANCELLED");
    tx.send(false).unwrap();
    drop(tx);
    assert_eq!(acquire(Some(&rx)).err().unwrap().code, "E_MODEL_CANCELLED");
    let expired = Budget {
        cancelled: None,
        deadline: Instant::now(),
    };
    assert_eq!(expired.check().unwrap_err().code, "E_MODEL_LOCAL_TIMEOUT");
}

#[test]
#[ignore = "explicit GPU test with the pinned local assets and a generated solid red image only"]
fn offline_vision_and_idle_release() {
    let start = Instant::now();
    let first = acquire(None).unwrap();
    eprintln!("Cold start verified in {:?}", start.elapsed());
    first.check().unwrap();
    let observer = first.0.process.observer();
    let second = thread::spawn(|| acquire(None).unwrap()).join().unwrap();
    assert!(Arc::ptr_eq(&first.0, &second.0));
    assert!(!first.key().is_empty() && first.key() == second.key());
    let mut png = std::io::Cursor::new(Vec::<u8>::new());
    image::RgbImage::from_pixel(112, 112, image::Rgb([255, 0, 0]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    use base64::{Engine, engine::general_purpose::STANDARD};
    let data = format!("data:image/png;base64,{}", STANDARD.encode(png.get_ref()));
    let body = serde_json::json!({"model":ALIAS,"max_tokens":24,"temperature":0,
    "messages":[{"role":"user","content":[
        {"type":"image_url","image_url":{"url":data}},
        {"type":"text","text":"Name the solid color in this image. Reply with one English word."}
    ]}]});
    let bytes = request_model_checked(
        crate::core::config::ModelConfig::BUNDLED,
        "",
        &body,
        Duration::from_secs(90),
        None,
        || first.check(),
    )
    .unwrap();
    let answer = completed_answer(&bytes).unwrap();
    assert!(
        answer
            .trim_matches(|c: char| !c.is_ascii_alphabetic())
            .eq_ignore_ascii_case("red")
    );
    // A timed-out or paused request cannot retain a lease or invalidate a
    // simultaneous user. No request or credential appears in failure output.
    let bundled = crate::core::config::ModelConfig::BUNDLED;
    let timed = request_model_checked(bundled, "", &body, Duration::from_nanos(1), None, || Ok(()));
    assert_eq!(timed.err().unwrap().code, "E_MODEL_TIMEOUT");
    let (tx, rx) = watch::channel(false);
    let mut checks = 0;
    let paused =
        request_model_checked(bundled, "", &body, Duration::from_secs(5), Some(rx), || {
            checks += 1;
            if checks == 2 {
                tx.send(true).unwrap();
            }
            Ok(())
        });
    assert_eq!(paused.err().unwrap().code, "E_MODEL_CANCELLED");
    assert_eq!(ACTIVE.lock().unwrap().as_ref().unwrap().users, 2);
    drop(first);
    second.check().unwrap();
    let process = HANDLE(observer.as_raw_handle());
    assert_eq!(unsafe { WaitForSingleObject(process, 0) }, WAIT_TIMEOUT);
    drop(second);
    thread::sleep(Duration::from_millis(250));
    let reused = acquire(None).unwrap();
    assert_eq!(unsafe { WaitForSingleObject(process, 0) }, WAIT_TIMEOUT);
    drop(reused);
    let idle = Instant::now();
    assert_eq!(
        unsafe { WaitForSingleObject(process, 52_000) },
        WAIT_OBJECT_0
    );
    assert!(idle.elapsed() >= Duration::from_secs(44));
    assert!(ACTIVE.lock().unwrap().is_none());
}

#[test]
#[ignore = "explicit GPU test of the job when a synthetic owner exits without running destructors"]
fn process_exit_closes_the_job() {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        os::windows::{
            io::{FromRawHandle, OwnedHandle},
            process::CommandExt,
        },
        process::{Command, Stdio},
    };
    use windows::Win32::System::Threading::{CREATE_NO_WINDOW, OpenProcess, PROCESS_SYNCHRONIZE};
    const MARKER: &str = "WECHAT_INTERNAL_MODEL_OWNER_TEST";
    if std::env::var_os(MARKER).is_some() {
        let lease = acquire(None).unwrap();
        lease.check().unwrap();
        // Disclose only this test's own child PID to its parent through a private pipe.
        println!("\nowned-model {}", lease.0.process.id());
        std::io::stdout().flush().unwrap();
        let _ = std::io::stdin().read(&mut [0u8]);
        std::process::exit(0);
    }
    let mut owner = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "core::local_inference::tests::process_exit_closes_the_job",
            "--nocapture",
        ])
        .env(MARKER, "1")
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let id = BufReader::new(owner.stdout.take().unwrap())
        .lines()
        .map_while(std::result::Result::ok)
        .find_map(|s| s.strip_prefix("owned-model ")?.parse::<u32>().ok())
        .expect("own model unavailable");
    // Observe termination of this exact model process, without touching other processes.
    let child = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, id) }.unwrap();
    let handle = unsafe { OwnedHandle::from_raw_handle(child.0) };
    let raw = HANDLE(handle.as_raw_handle());
    assert_eq!(unsafe { WaitForSingleObject(raw, 0) }, WAIT_TIMEOUT);
    drop(owner.stdin.take());
    assert!(owner.wait().unwrap().success());
    assert_eq!(unsafe { WaitForSingleObject(raw, 8000) }, WAIT_OBJECT_0);
}
