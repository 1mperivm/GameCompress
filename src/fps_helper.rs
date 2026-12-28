//! One-shot, local ETW helper. The launcher owns the only pipe instance.
//! Neither endpoint accepts a path, command, or arbitrary text over IPC.
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::OsString,
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::*,
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        Pipes::*,
        Threading::GetProcessId,
    },
    UI::{Shell::*, WindowsAndMessaging::SW_HIDE},
};

const MAX: usize = 131_072;
const FAILED: u32 = u32::MAX;
const DELAY: Duration = Duration::from_secs(3);

fn name(parent: u32) -> Vec<u16> {
    crate::wide(format!(r"\\.\pipe\GameCompress.FPS.{parent}"))
}

fn owned(h: HANDLE) -> Result<OwnedHandle> {
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error().into());
    }
    // Every successful creator transfers one handle to this owner.
    Ok(unsafe { OwnedHandle::from_raw_handle(h) })
}

fn launch(parent: u32, pid: u32, corner: u8) -> Result<OwnedHandle> {
    let exe = crate::wide(std::env::current_exe()?);
    let verb = crate::wide("runas");
    let args = crate::wide(format!("--fps-helper {parent} {pid} {corner}"));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpFile: exe.as_ptr(),
        lpVerb: verb.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    unsafe {
        let com = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        let result = if ShellExecuteExW(&mut info) == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_CANCELLED as i32) {
                Err(anyhow::anyhow!("Пользователь отменил запрос UAC"))
            } else {
                Err(err.into())
            }
        } else {
            owned(info.hProcess)
        };
        if com >= 0 {
            CoUninitialize();
        }
        result
    }
}

fn available(h: HANDLE) -> Result<usize> {
    let mut count = 0;
    if unsafe { PeekNamedPipe(h, null_mut(), 0, null_mut(), &mut count, null_mut()) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(count as usize)
}

// Both pipe endpoints use PIPE_NOWAIT. All waits, including a stalled reader,
// are bounded, and a disconnected peer is never reconnected.
fn send(h: HANDLE, mut bytes: &[u8]) -> Result<()> {
    let start = Instant::now();
    while !bytes.is_empty() {
        ensure!(start.elapsed().as_secs() < 10, "Истекло время передачи ETW");
        let mut n = 0;
        if unsafe {
            WriteFile(
                h,
                bytes.as_ptr(),
                bytes.len().min(32768) as u32,
                &mut n,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        if n == 0 {
            thread::sleep(Duration::from_millis(5));
        }
        bytes = &bytes[n as usize..];
    }
    Ok(())
}

fn receive(h: HANDLE, mut buf: &mut [u8], mut poll: impl FnMut() -> Result<()>) -> Result<()> {
    while !buf.is_empty() {
        poll()?;
        let count = available(h)?.min(buf.len());
        if count == 0 {
            thread::sleep(Duration::from_millis(100));
            continue;
        }
        let mut n = 0;
        if unsafe { ReadFile(h, buf.as_mut_ptr(), count as u32, &mut n, null_mut()) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        ensure!(n != 0, "Канал ETW закрыт");
        buf = &mut buf[n as usize..];
    }
    Ok(())
}

fn request(pid: u32, corner: u8, stop: &AtomicBool, notify: &dyn Fn(String)) -> Result<Vec<f64>> {
    let parent = std::process::id();
    let pipe = owned(unsafe {
        CreateNamedPipeW(
            name(parent).as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            128,
            65536,
            0,
            null(),
        )
    })
    .context("Не удалось открыть локальный канал ETW")?;
    let h = pipe.as_raw_handle();
    let check = || -> Result<()> {
        ensure!(!stop.load(Ordering::Relaxed), "Замер отменён");
        Ok(())
    };
    check()?;
    // A delayed approval cannot start a measurement after cancellation:
    // the child must receive an ACK from the still-live verified server.
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new().spawn(move || {
        let _ = tx.send(launch(parent, pid, corner));
    })?;
    let start = Instant::now();
    let child = loop {
        check()?;
        ensure!(start.elapsed().as_secs() < 90, "Истекло время ожидания UAC");
        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok(result) => break result?,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => bail!("Сбой запуска помощника ETW"),
        }
    };
    let expected = unsafe { GetProcessId(child.as_raw_handle()) };
    ensure!(expected != 0, "Не удалось проверить процесс помощника ETW");
    let start = Instant::now();
    loop {
        check()?;
        ensure!(
            start.elapsed().as_secs() < 10,
            "Помощник ETW не подключился"
        );
        unsafe { ConnectNamedPipe(h, null_mut()) };
        let mut client = 0;
        if unsafe { GetNamedPipeClientProcessId(h, &mut client) } != 0 && client != 0 {
            ensure!(client == expected, "Неизвестный клиент ETW");
            break;
        }
        thread::sleep(Duration::from_millis(40));
    }
    send(h, &[1])?;
    let start = Instant::now();
    let mut next = 0;
    let mut poll = || -> Result<()> {
        check()?;
        let elapsed = start.elapsed();
        ensure!(
            elapsed.as_secs() < if pid == 0 { 20 } else { 115 },
            "Истекло время замера"
        );
        if pid != 0 && elapsed >= DELAY {
            let secs = (elapsed - DELAY).as_secs().min(90);
            if secs >= next {
                notify(format!("Замер Present  ·  {secs} / 90 с"));
                next = secs + 1;
            }
        }
        Ok(())
    };
    let mut count = [0; 4];
    receive(h, &mut count, &mut poll)?;
    let count = u32::from_le_bytes(count);
    ensure!(count != FAILED, "Помощнику не удалось получить данные ETW");
    ensure!(
        count as usize <= MAX && (count == 0) == (pid == 0),
        "Неверная длина ответа ETW"
    );
    let mut bytes = vec![0; count as usize * 8];
    receive(h, &mut bytes, poll)?;
    let mut frames = Vec::with_capacity(count as usize);
    for raw in bytes.chunks_exact(8) {
        let ms = f64::from_le_bytes(raw.try_into()?);
        ensure!(ms.is_finite() && ms > 0., "Неверный интервал ETW");
        frames.push(ms);
    }
    Ok(frames)
}

pub fn elevated(pid: u32, stop: &AtomicBool, notify: &dyn Fn(String)) -> Result<Vec<f64>> {
    ensure!(pid != 0, "Игра закрыта");
    request(pid, crate::hud_corner(), stop, notify)
}

pub fn probe() -> Result<()> {
    request(0, 0, &AtomicBool::new(false), &|_| {})?;
    Ok(())
}

pub fn run(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let mut number = || -> Result<u32> {
        let arg = args.next().context("Нет аргумента ETW")?;
        let arg = arg.to_str().context("Неверный аргумент ETW")?;
        ensure!(
            arg.bytes().all(|v| v.is_ascii_digit()),
            "Неверное число ETW"
        );
        Ok(arg.parse()?)
    };
    let parent = number()?;
    let pid = number()?;
    let corner = u8::try_from(number()?)?;
    ensure!(
        parent != 0 && corner <= 4 && (pid != 0 || corner == 0) && args.next().is_none(),
        "Неверные параметры ETW"
    );
    // Only the local, fixed pipe namespace is reachable. The unelevated
    // server may identify this client but cannot impersonate its token.
    let pipe = owned(unsafe {
        CreateFileW(
            name(parent).as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            null_mut(),
        )
    })?;
    let h = pipe.as_raw_handle();
    let mut server = 0;
    ensure!(
        unsafe { GetNamedPipeServerProcessId(h, &mut server) } != 0 && server == parent,
        "Неизвестный сервер ETW"
    );
    ensure!(
        unsafe { SetNamedPipeHandleState(h, &PIPE_NOWAIT, null(), null()) } != 0,
        "Ошибка режима канала ETW"
    );
    let start = Instant::now();
    let mut ack = [0];
    receive(h, &mut ack, || {
        ensure!(start.elapsed().as_secs() < 10, "Нет подтверждения ETW");
        Ok(())
    })?;
    ensure!(ack == [1], "Неверное подтверждение ETW");
    let result = if pid == 0 {
        crate::native_fps::probe().map(|_| Vec::new())
    } else {
        let start = Instant::now();
        while start.elapsed() < DELAY {
            ensure!(available(h)? == 0, "Замер отменён");
            thread::sleep(Duration::from_millis(100));
        }
        let stop = AtomicBool::new(false);
        let notify = |_: String| {
            if !matches!(available(h), Ok(0)) || start.elapsed().as_secs() > 105 {
                stop.store(true, Ordering::Relaxed);
            }
        };
        crate::native_fps::capture_local(pid, &stop, &notify, corner)
    };
    let frames = match result {
        Ok(data) if data.len() <= MAX => data,
        _ => return send(h, &FAILED.to_le_bytes()),
    };
    send(h, &(frames.len() as u32).to_le_bytes())?;
    let mut block = Vec::with_capacity(32768);
    for chunk in frames.chunks(4096) {
        block.clear();
        for ms in chunk {
            block.extend_from_slice(&ms.to_le_bytes());
        }
        send(h, &block)?;
    }
    Ok(())
}
