//! A video held in memory (`crate::held`) as Media Foundation's file reader
//! takes one: what can't be decoded directly (see `direct`) goes that way.

use std::ffi::c_void;
use std::io::{Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use windows::Win32::Foundation::{E_NOTIMPL, S_FALSE, S_OK, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION, STG_E_INVALIDPOINTER};
use windows::Win32::Media::MediaFoundation::{IMFAttributes, IMFByteStream, MF_BYTESTREAM_CONTENT_TYPE, MFCreateMFByteStreamOnStream};
use windows::Win32::System::Com::{ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET};
use windows::core::{HRESULT, Interface, Ref, implement, w};

use crate::held::{Memory, Source};

/// `video`, to read from its start. It's kept for as long as that's read.
pub(super) fn open(video: Arc<Memory>) -> Result<IMFByteStream> {
    let stream: IStream = Stream(Mutex::new(Source::Held(video, 0))).into();
    // SAFETY: plain calls on objects of our own.
    unsafe {
        let bytes = MFCreateMFByteStreamOnStream(&stream).context("no stream of the video in memory")?;
        // It has no name to tell by.
        bytes.cast::<IMFAttributes>()?.SetString(&MF_BYTESTREAM_CONTENT_TYPE, w!("video/mp4"))?;
        Ok(bytes)
    }
}

/// Only read: it answers no to all else.
#[implement(IStream)]
struct Stream(Mutex<Source>);

impl ISequentialStream_Impl for Stream_Impl {
    fn Read(&self, to: *mut c_void, len: u32, read: *mut u32) -> HRESULT {
        if to.is_null() {
            return STG_E_INVALIDPOINTER;
        }
        // SAFETY: the caller's own `len` bytes; memory is all there is to
        // read from, so they're written before they're looked at.
        let buf = unsafe { std::slice::from_raw_parts_mut(to.cast::<u8>(), len as usize) };
        let n = self.0.lock().unwrap().read(buf).unwrap_or(0);
        if !read.is_null() {
            // SAFETY: there to be written to.
            unsafe { *read = n as u32 };
        }
        if n == buf.len() { S_OK } else { S_FALSE }
    }

    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for Stream_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, now: *mut u64) -> windows::core::Result<()> {
        let to = match from {
            STREAM_SEEK_SET => SeekFrom::Start(by as u64),
            STREAM_SEEK_CUR => SeekFrom::Current(by),
            STREAM_SEEK_END => SeekFrom::End(by),
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        let at = self.0.lock().unwrap().seek(to).map_err(|_| STG_E_INVALIDFUNCTION)?;
        if !now.is_null() {
            // SAFETY: there to be written to.
            unsafe { *now = at };
        }
        Ok(())
    }

    fn Stat(&self, to: *mut STATSTG, _: &STATFLAG) -> windows::core::Result<()> {
        if to.is_null() {
            return Err(STG_E_INVALIDPOINTER.into());
        }
        let size = self.0.lock().unwrap().size().unwrap_or(0);
        // SAFETY: there to be written to.
        unsafe { to.write(STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: size, ..Default::default() }) };
        Ok(())
    }

    fn SetSize(&self, _: u64) -> windows::core::Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self, _: &STGC) -> windows::core::Result<()> {
        Ok(())
    }

    fn Revert(&self) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Clone(&self) -> windows::core::Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read as Media Foundation reads: on, from anywhere, and past its end.
    #[test]
    fn reads_and_seeks() {
        crate::win::system::com_init();
        crate::win::system::mf_startup().unwrap();
        let bytes = open(Memory::of(b"0123456789").unwrap()).unwrap();
        // SAFETY: `buf` and `n` live through the calls.
        unsafe {
            let (mut buf, mut n) = ([0u8; 6], 0);
            assert_eq!(bytes.GetLength().unwrap(), 10);
            bytes.SetCurrentPosition(7).unwrap();
            bytes.Read(&mut buf, &mut n).unwrap();
            assert_eq!(&buf[..n as usize], b"789");
            bytes.SetCurrentPosition(2).unwrap();
            bytes.Read(&mut buf, &mut n).unwrap();
            assert_eq!(&buf[..n as usize], b"234567");
        }
    }
}
