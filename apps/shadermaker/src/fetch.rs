//! The files of others that the port needs, fetched from those who make them (`MAKE.cmd`): Microsoft's Direct3D runtime,
//! NVIDIA's DLSS and Streamline. None of them comes with the port. Only the packages below are fetched, over https and from these
//! addresses, and a file is put in its place only if it is, byte for byte, the one the port was tested with.

use std::io::Write;
use std::path::Path;

use windows_sys::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest,
};
use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

use crate::{Result, at, put};

/// A file out of a package: its name there, where it goes below `bin`, and the SHA-256 of what it must be.
struct Wanted(&'static str, &'static str, &'static str);

struct Package {
    /// What `MAKE.cmd` calls it.
    name: &'static str,
    says: &'static str,
    host: &'static str,
    path: &'static str,
    files: &'static [Wanted],
}

const PACKAGES: [Package; 2] = [
    Package {
        name: "direct3d",
        says: "Microsoft's Direct3D 12 runtime 1.620.2 (34 MB)",
        host: "www.nuget.org",
        path: "/api/v2/package/Microsoft.Direct3D.D3D12/1.620.2",
        files: &[
            Wanted("build/native/bin/x64/D3D12Core.dll", "D3D12/D3D12Core.dll", "70a6d47d335b4a15180544c01a35b84474522a369dc582d85fe057313a3aeaa0"),
            Wanted("LICENSE.txt", "D3D12/LICENSE.txt", "c30b054818f141f016901bbb6260069bed3bdb0ee30bbad52f389258ec1a50af"),
        ],
    },
    Package {
        name: "nvidia",
        says: "NVIDIA's DLSS, Ray Reconstruction, frame generation and Reflex: Streamline 2.14.16 (263 MB)",
        host: "github.com",
        path: "/NVIDIA-RTX/Streamline/releases/download/v2.14.16/streamline-sdk-v2.14.16.zip",
        files: &[
            Wanted("bin/x64/nvngx_dlss.dll", "dlss/nvngx_dlss.dll", "d00b5b0ab29c3ca101b70c3a5ecb3a01b7ef33766a3383a28a18623083e6123e"),
            Wanted("bin/x64/nvngx_dlssd.dll", "dlss/nvngx_dlssd.dll", "b49435ae346f227feafe7bbe937d88277ea0ee7323975ec06488f377fdb46cee"),
            Wanted("bin/x64/nvngx_dlss.dll", "streamline/nvngx_dlss.dll", "d00b5b0ab29c3ca101b70c3a5ecb3a01b7ef33766a3383a28a18623083e6123e"),
            Wanted("bin/x64/nvngx_dlssg.dll", "streamline/nvngx_dlssg.dll", "8d59d49b36410dd6b62fef2503a5871d347415bd85d943fa0848563a95dd50c7"),
            Wanted("bin/x64/sl.common.dll", "streamline/sl.common.dll", "38eea3b4209afc455636ea372b5933d65fcc13becec6c84d101dcfc4d8648f75"),
            Wanted("bin/x64/sl.dlss.dll", "streamline/sl.dlss.dll", "18871eea87c90345da97d8109faa81ea7d5840e8d99b51b55b0e46cfa177f84e"),
            Wanted("bin/x64/sl.dlss_g.dll", "streamline/sl.dlss_g.dll", "3ed9538df724993bea8a050195a6a78b9c8c8a566d5b05ade477aab3c390e90f"),
            Wanted("bin/x64/sl.interposer.dll", "streamline/sl.interposer.dll", "b1d7395aebd7b9722841d64dcf7433680020b6a8e421f851c16d5ba0c2182edf"),
            Wanted("bin/x64/sl.pcl.dll", "streamline/sl.pcl.dll", "5698c38e722318681f215c9fe68e45b9bedd51378acc699d8eee26e961e57770"),
            Wanted("bin/x64/sl.reflex.dll", "streamline/sl.reflex.dll", "443577e869352436ff7ec8f4d9c90418d3e95368436ce219261e0f4f07a38122"),
            Wanted("bin/x64/nvngx_dlss.license.txt", "streamline/nvngx_dlss.license.txt", "3027f23ca5a46dd9cb8183fbd522983a86f64d7daac5982912bf9f214671f294"),
            Wanted("bin/x64/reflex.license.txt", "streamline/reflex.license.txt", "ebf83c07fb3b2939908c3795d887afde3161c89a28ba391724efc784ce1bdabe"),
            Wanted("license.txt", "streamline/license.txt", "7b6f23e7d6f3ad6292f9308d2b42cdc3d82ae4e9b2abb55f230279d83bedd43d"),
        ],
    },
];

fn package(name: &str) -> Result<&'static Package> {
    PACKAGES.iter().find(|p| p.name == name).ok_or_else(|| format!("There is no package {name}."))
}

fn sha256(data: &[u8]) -> String {
    let mut out = [0u8; 32];
    // (Lengths of 32 bits: no file here is near that.)
    // SAFETY: the input and the output are as long as said; the handle is one of Windows' own that needs no opening.
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, std::ptr::null(), 0, data.as_ptr(), data.len() as u32, out.as_mut_ptr(), 32) };
    if status != 0 {
        return String::new();
    }
    out.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether all of package `name` is below `bin`. The Direct3D runtime has to be the very one: `larp.exe` says which it wants, and Windows
/// starts no other. Of NVIDIA's files somebody may have put newer ones there.
pub fn there(bin: &Path, name: &str) -> Result<bool> {
    let exact = name != "nvidia";
    Ok(package(name)?.files.iter().filter(|w| w.1.ends_with(".dll")).all(|w| std::fs::read(bin.join(w.1)).is_ok_and(|data| !exact || sha256(&data) == w.2)))
}

/// Fetches package `name` and puts its files below `bin`. A file with one of their names that is another one is kept as `<name>.before`; of
/// NVIDIA's only what is missing is put there, for a newer one may be somebody's own choice.
pub fn fetch(bin: &Path, name: &str) -> Result<()> {
    let package = package(name)?;
    if there(bin, name)? {
        println!("  {}: there already", package.says);
        return Ok(());
    }
    println!("  {}\n    from https://{}{}", package.says, package.host, package.path);
    let data = get(package.host, package.path)?;
    // All of them are looked at before the first is written.
    let mut files = Vec::new();
    for Wanted(from, to, sha) in package.files {
        let one = unzip(&data, from).ok_or_else(|| format!("{from} is not in what came from {}.", package.host))?;
        if sha256(&one) != *sha {
            return Err(format!("{from} from {} is not the file it should be. Nothing was changed.", package.host));
        }
        files.push((bin.join(to), one));
    }
    for (to, one) in files {
        std::fs::create_dir_all(to.parent().expect("a folder below bin")).map_err(at(&to))?;
        if let Ok(old) = std::fs::read(&to) {
            if old == one || (name == "nvidia" && !old.is_empty()) {
                continue;
            }
            let mut before = to.clone().into_os_string();
            before.push(".before");
            std::fs::rename(&to, &before).map_err(at(&to))?;
        }
        put(&to, |new| std::fs::write(new, &one).map_err(at(new)))?;
    }
    println!("    done, every file checked");
    Ok(())
}

/// One of Windows' handles for a request, closed with it.
struct Handle(*mut std::ffi::c_void);
impl Handle {
    fn of(raw: *mut std::ffi::c_void) -> Result<Handle> {
        if raw.is_null() { Err(last()) } else { Ok(Handle(raw)) }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: a handle of WinHTTP's that nobody else closes.
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn last() -> String {
    format!("The download did not work (Windows says {}). Is this PC online?", std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// `https://<host><path>`, whole. (Windows' own client: its certificates and its proxy, and it follows no way from https to http.)
fn get(host: &str, path: &str) -> Result<Vec<u8>> {
    let ok = |done: i32| if done == 0 { Err(last()) } else { Ok(()) };
    let (agent, host, get, path) = (wide("shadermaker"), wide(host), wide("GET"), wide(path));
    // SAFETY: every text ends in a nought and lives through its call, every handle until the end, and buffers are as long as said.
    unsafe {
        let session = Handle::of(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null(), std::ptr::null(), 0))?;
        let connection = Handle::of(WinHttpConnect(session.0, host.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0))?;
        let request = Handle::of(WinHttpOpenRequest(connection.0, get.as_ptr(), path.as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), WINHTTP_FLAG_SECURE))?;
        ok(WinHttpSendRequest(request.0, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0))?;
        ok(WinHttpReceiveResponse(request.0, std::ptr::null_mut()))?;
        let number = |what: u32| {
            let (mut value, mut size) = (0u32, 4u32);
            let done = WinHttpQueryHeaders(request.0, what | WINHTTP_QUERY_FLAG_NUMBER, std::ptr::null(), (&raw mut value).cast(), &mut size, std::ptr::null_mut());
            (done != 0).then_some(value)
        };
        match number(WINHTTP_QUERY_STATUS_CODE) {
            Some(200) => {}
            other => return Err(format!("The download did not work: the server answered {}.", other.unwrap_or(0))),
        }
        let size = number(WINHTTP_QUERY_CONTENT_LENGTH).unwrap_or(0) as usize;
        let mut data = Vec::with_capacity(size.min(1 << 30));
        let mut piece = vec![0u8; 1 << 20];
        let mut said = 0;
        loop {
            let mut n = 0u32;
            ok(WinHttpReadData(request.0, piece.as_mut_ptr().cast(), piece.len() as u32, &mut n))?;
            if n == 0 {
                break;
            }
            data.extend_from_slice(&piece[..n as usize]);
            if data.len() >> 20 != said {
                said = data.len() >> 20;
                print!("\r    {said} of {} MB   ", size >> 20);
                let _ = std::io::stdout().flush();
            }
        }
        println!();
        if size != 0 && data.len() != size {
            return Err("The download broke off. Start again.".to_owned());
        }
        Ok(data)
    }
}

/// The file `name` of the zip archive `data`.
fn unzip(data: &[u8], name: &str) -> Option<Vec<u8>> {
    let u16_at = |at: usize| Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?) as usize);
    let u32_at = |at: usize| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize);
    // The list stands at the end, and behind it where it begins.
    let end = memchr::memmem::rfind(data, b"PK\x05\x06")?;
    let (count, mut at) = (u16_at(end + 10)?, u32_at(end + 16)?);
    for _ in 0..count {
        if data.get(at..at + 4)? != b"PK\x01\x02" {
            return None;
        }
        let (how, packed, size) = (u16_at(at + 10)?, u32_at(at + 20)?, u32_at(at + 24)?);
        let (names, extra, comment, head) = (u16_at(at + 28)?, u16_at(at + 30)?, u16_at(at + 32)?, u32_at(at + 42)?);
        if data.get(at + 46..at + 46 + names)? == name.as_bytes() {
            let from = head + 30 + u16_at(head + 26)? + u16_at(head + 28)?;
            let packed = data.get(from..from.checked_add(packed)?)?;
            if how == 0 {
                return Some(packed.to_vec());
            }
            if how != 8 || size > 1 << 30 {
                return None;
            }
            let mut out = vec![0; size];
            let mut state = zlib_rs::Inflate::new(false, 15);
            let status = state.decompress(packed, &mut out, zlib_rs::InflateFlush::Finish).ok()?;
            return (status == zlib_rs::Status::StreamEnd && state.total_out() as usize == size).then_some(out);
        }
        at += 46 + names + extra + comment;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_known_by_its_sha256() {
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn a_file_comes_out_of_an_archive_whole_or_not_at_all() {
        // Two files: `a` as it is, `b` deflated ("hello hello hello hello").
        let packed = [0xCB, 0x48, 0xCD, 0xC9, 0xC9, 0x57, 0xC8, 0x40, 0x27, 0x01];
        let (mut zip, mut list): (Vec<u8>, Vec<u8>) = Default::default();
        for (name, how, body, size) in [("a", 0u16, &b"as it is"[..], 8u32), ("b", 8, &packed[..], 23)] {
            let head = zip.len() as u32;
            zip.extend(b"PK\x03\x04");
            zip.extend([0; 22]);
            zip.extend([1, 0, 0, 0]);
            zip.extend(name.bytes());
            zip.extend(body);
            list.extend(b"PK\x01\x02");
            list.extend([0; 6]);
            list.extend(how.to_le_bytes());
            list.extend([0; 8]);
            list.extend((body.len() as u32).to_le_bytes());
            list.extend(size.to_le_bytes());
            list.extend([1, 0]);
            list.extend([0; 12]);
            list.extend(head.to_le_bytes());
            list.extend(name.bytes());
        }
        let at = zip.len() as u32;
        zip.extend(&list);
        zip.extend(b"PK\x05\x06");
        zip.extend([0; 6]);
        zip.extend([2, 0]);
        zip.extend((list.len() as u32).to_le_bytes());
        zip.extend(at.to_le_bytes());
        zip.extend([0; 2]);
        assert_eq!(unzip(&zip, "a").unwrap(), b"as it is");
        assert_eq!(unzip(&zip, "b").unwrap(), b"hello hello hello hello");
        assert!(unzip(&zip, "c").is_none());
        assert!(unzip(&zip[..zip.len() - 30], "a").is_none());
        assert!(unzip(b"PK", "a").is_none());
    }
}
