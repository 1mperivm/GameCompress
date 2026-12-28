//! Синхронные операции Win32. Изменения файлов игр требуют уже проверенный открытый дескриптор.
use std::{
    fs::{self, File},
    io,
    os::windows::{ffi::OsStrExt, fs::MetadataExt, io::AsRawHandle},
    path::Path,
    ptr::{self, null, null_mut},
};
use tempfile::TempPath;
use windows_sys::Win32::{
    Foundation::{ERROR_COMPRESSION_NOT_BENEFICIAL, FILETIME, GetLastError, SetLastError},
    Storage::FileSystem::*,
    System::{
        IO::DeviceIoControl,
        Ioctl::{FSCTL_DELETE_EXTERNAL_BACKING, FSCTL_SET_COMPRESSION},
        Threading::{GetCurrentProcess, GetProcessTimes},
    },
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Plain,
    Ntfs,
    Wof(u32),
}

pub const MODES: [(&str, Mode); 6] = [
    ("plain", Mode::Plain),
    ("LZNT1", Mode::Ntfs),
    ("XPRESS4K", Mode::Wof(FILE_PROVIDER_COMPRESSION_XPRESS4K)),
    ("XPRESS8K", Mode::Wof(FILE_PROVIDER_COMPRESSION_XPRESS8K)),
    ("XPRESS16K", Mode::Wof(FILE_PROVIDER_COMPRESSION_XPRESS16K)),
    ("LZX", Mode::Wof(FILE_PROVIDER_COMPRESSION_LZX)),
];

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn check(hr: i32) -> io::Result<()> {
    if hr < 0 {
        Err(io::Error::other(format!("WOF HRESULT 0x{hr:08X}")))
    } else {
        Ok(())
    }
}

pub fn stored_bytes(path: &Path) -> io::Result<u64> {
    let path = wide(path);
    let mut high = 0;
    // SAFETY: path завершается нулём, high доступен для записи до конца вызова.
    let low = unsafe {
        SetLastError(0);
        let low = GetCompressedFileSizeW(path.as_ptr(), &mut high);
        if low == u32::MAX && GetLastError() != 0 {
            return Err(io::Error::last_os_error());
        }
        low
    };
    Ok(u64::from(high) << 32 | u64::from(low))
}

pub fn mode(path: &Path) -> io::Result<Mode> {
    let name = wide(path);
    let (mut external, mut provider) = (0, 0);
    let mut info = WOF_FILE_COMPRESSION_INFO_V1::default();
    let mut bytes = size_of_val(&info) as u32;
    // SAFETY: все указатели ссылаются на живые переменные соответствующего типа и размера.
    check(unsafe {
        WofIsExternalFile(
            name.as_ptr(),
            &mut external,
            &mut provider,
            ptr::from_mut(&mut info).cast(),
            &mut bytes,
        )
    })?;
    if external != 0 {
        if provider != WOF_PROVIDER_FILE || bytes as usize != size_of_val(&info) {
            return Err(io::Error::other(format!(
                "Unexpected WOF provider {provider}, info size {bytes}"
            )));
        }
        Ok(Mode::Wof(info.Algorithm))
    } else if fs::metadata(path)?.file_attributes() & FILE_ATTRIBUTE_COMPRESSED != 0 {
        Ok(Mode::Ntfs)
    } else {
        Ok(Mode::Plain)
    }
}

fn control(path: &TempPath, format: Option<u16>) -> io::Result<()> {
    let f = File::options()
        .read(true)
        .write(format.is_some())
        .open(path)?;
    change(&f, format)
}
pub fn change(f: &File, format: Option<u16>) -> io::Result<()> {
    let (code, data, size) = match &format {
        Some(value) => (
            FSCTL_SET_COMPRESSION,
            ptr::from_ref(value).cast(),
            size_of_val(value) as u32,
        ),
        None => (FSCTL_DELETE_EXTERNAL_BACKING, null(), 0),
    };
    let mut returned = 0;
    // SAFETY: синхронная операция, f и входной USHORT (если он нужен) живы до возврата.
    let ok = unsafe {
        DeviceIoControl(
            f.as_raw_handle(),
            code,
            data,
            size,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn apply(path: &TempPath, target: Mode) -> io::Result<&'static str> {
    match target {
        Mode::Plain => return Ok("baseline"),
        Mode::Ntfs => control(path, Some(COMPRESSION_FORMAT_LZNT1))?,
        Mode::Wof(algorithm) => {
            let f = File::open(path)?;
            return compress(&f, algorithm);
        }
    }
    Ok("applied")
}
pub fn compress(f: &File, algorithm: u32) -> io::Result<&'static str> {
    let info = WOF_FILE_COMPRESSION_INFO_V1 {
        Algorithm: algorithm,
        Flags: 0,
    };
    // SAFETY: f владеет дескриптором, структура V1 и её размер соответствуют провайдеру FILE.
    let hr = unsafe {
        WofSetFileDataLocation(
            f.as_raw_handle(),
            WOF_PROVIDER_FILE,
            ptr::from_ref(&info).cast(),
            size_of_val(&info) as u32,
        )
    };
    if hr as u32 == (0x8007_0000 | ERROR_COMPRESSION_NOT_BENEFICIAL) {
        return Ok("no_gain");
    }
    check(hr)?;
    Ok("applied")
}

pub fn restore(path: &TempPath) -> io::Result<()> {
    match mode(path)? {
        Mode::Plain => Ok(()),
        Mode::Ntfs => control(path, Some(COMPRESSION_FORMAT_NONE)),
        Mode::Wof(_) => control(path, None),
    }
}

pub fn cpu_seconds() -> io::Result<f64> {
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: псевдодескриптор текущего процесса, четыре независимых выходных буфера FILETIME.
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut start,
            &mut end,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let ticks = |v: FILETIME| (u64::from(v.dwHighDateTime) << 32) | u64::from(v.dwLowDateTime);
    Ok((ticks(kernel) + ticks(user)) as f64 / 10_000_000.0)
}
