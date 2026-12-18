//! Media Foundation helpers: media types, encoder enumeration, samples and the GPU read-back.

use std::ffi::c_void;

use windows::Win32::Graphics::Direct3D11::{D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFMediaBuffer, IMFMediaType, IMFSample, IMFTransform, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MFCreateAttributes,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_ADAPTER_LUID,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_FRIENDLY_NAME_Attribute, MFT_REGISTER_TYPE_INFO, MFTEnum2, MFVideoFormat_H264,
    MFVideoFormat_NV12,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::PWSTR;

use crate::capture::{Gpu, os};
use crate::{MediaError, Size};

#[allow(clippy::cast_sign_loss)] // event types are small positive numbers
pub(super) fn event(kind: i32) -> u32 {
    kind as u32
}

pub(super) fn set_guid(t: &IMFMediaType, key: &windows::core::GUID, value: &windows::core::GUID) -> Result<(), MediaError> {
    // SAFETY: both GUIDs are valid for the call.
    unsafe { t.SetGUID(key, value) }.map_err(os("media type"))
}

pub(super) fn set_u32(t: &IMFMediaType, key: &windows::core::GUID, value: u32) -> Result<(), MediaError> {
    // SAFETY: the key is valid for the call.
    unsafe { t.SetUINT32(key, value) }.map_err(os("media type"))
}

pub(super) fn set_u64(t: &IMFMediaType, key: &windows::core::GUID, value: u64) -> Result<(), MediaError> {
    // SAFETY: the key is valid for the call.
    unsafe { t.SetUINT64(key, value) }.map_err(os("media type"))
}

/// The most input types asked of an encoder before a new one is made.
const INPUT_TYPES_MAX: u32 = 32;

/// The encoder's own NV12 input type if it offers one, else a new one.
pub(super) fn nv12_input_type(mft: &IMFTransform) -> Result<IMFMediaType, MediaError> {
    for index in 0..INPUT_TYPES_MAX {
        // SAFETY: plain COM call; past the end it returns an error.
        let Ok(kind) = (unsafe { mft.GetInputAvailableType(0, index) }) else { break };
        // SAFETY: the key is a valid static GUID.
        if unsafe { kind.GetGUID(&MF_MT_SUBTYPE) }.is_ok_and(|s| s == MFVideoFormat_NV12) {
            return Ok(kind);
        }
    }
    // SAFETY: plain call.
    let kind: IMFMediaType = unsafe { MFCreateMediaType() }.map_err(os("media type"))?;
    set_guid(&kind, &MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    set_guid(&kind, &MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
    Ok(kind)
}

/// Hardware H.264 encoders that take NV12 on the GPU's adapter, best first.
pub(super) fn hardware_encoders(gpu: &Gpu) -> Result<Vec<IMFActivate>, MediaError> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    let mut attributes: Option<IMFAttributes> = None;
    // SAFETY: `attributes` is a valid place for the result.
    unsafe { MFCreateAttributes(&raw mut attributes, 1) }.map_err(os("attributes"))?;
    let attributes = attributes.ok_or(MediaError::Unsupported("no attributes"))?;
    // SAFETY: the key is a valid static GUID and the LUID bytes outlive the call.
    unsafe { attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, &gpu.luid) }.map_err(os("attributes"))?;
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: the type infos outlive the call; `list` and `count` are valid places for the results.
    unsafe {
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&raw const input),
            Some(&raw const output),
            &attributes,
            &raw mut list,
            &raw mut count,
        )
    }
    .map_err(os("hardware encoder list"))?;
    let mut found = Vec::new();
    if !list.is_null() {
        // SAFETY: MFTEnum2 returned `count` activation objects at `list`, an
        // array we now own; each is taken (moved out) exactly once below.
        let slots = unsafe { std::slice::from_raw_parts_mut(list, count as usize) };
        found.extend(slots.iter_mut().filter_map(Option::take));
        // SAFETY: the array came from CoTaskMemAlloc inside MFTEnum2 and its
        // entries were moved out above.
        unsafe { CoTaskMemFree(Some(list as *const c_void)) };
    }
    Ok(found)
}

pub(super) fn friendly_name(activate: &IMFActivate) -> Option<String> {
    let mut text = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: `text` and `len` are valid places for the results.
    unsafe { activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &raw mut text, &raw mut len) }.ok()?;
    // SAFETY: on success `text` is a NUL-terminated string from CoTaskMemAlloc.
    let name = unsafe { text.to_string() }.ok();
    // SAFETY: freed once, with the allocator that made it.
    unsafe { CoTaskMemFree(Some(text.0 as *const c_void)) };
    name
}

/// A memory buffer of `len` bytes in a sample.
pub(super) fn memory_sample(len: u32) -> Result<(IMFMediaBuffer, IMFSample), MediaError> {
    // SAFETY: plain call.
    let buffer = unsafe { MFCreateMemoryBuffer(len) }.map_err(os("buffer"))?;
    // SAFETY: plain call.
    let sample = unsafe { MFCreateSample() }.map_err(os("sample"))?;
    // SAFETY: plain COM call with a live buffer.
    unsafe { sample.AddBuffer(&buffer) }.map_err(os("sample"))?;
    Ok((buffer, sample))
}

/// Runs `f` on the buffer's bytes while it is locked.
pub(super) fn with_locked<T>(buffer: &IMFMediaBuffer, f: impl FnOnce(&[u8]) -> Result<T, MediaError>) -> Result<T, MediaError> {
    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut len = 0u32;
    // SAFETY: `ptr` and `len` are valid places for the address and length.
    unsafe { buffer.Lock(&raw mut ptr, None, Some(&raw mut len)) }.map_err(os("buffer lock"))?;
    let result = if ptr.is_null() {
        Err(MediaError::Unsupported("empty encoder buffer"))
    } else {
        // SAFETY: the buffer is locked and `len` bytes long from `ptr`; the
        // slice is gone before Unlock below.
        f(unsafe { std::slice::from_raw_parts(ptr, len as usize) })
    };
    // SAFETY: balances the Lock above.
    let _ = unsafe { buffer.Unlock() };
    result
}

/// The software path: copy the NV12 surface to the staging texture, map it
/// and copy its rows into the encoder's input buffer.
pub(super) fn read_back(
    gpu: &Gpu,
    surface: &ID3D11Texture2D,
    staging: &ID3D11Texture2D,
    buffer: &IMFMediaBuffer,
    size: Size,
) -> Result<(), MediaError> {
    // SAFETY: both textures are live, NV12, the same size.
    unsafe { gpu.context.CopyResource(staging, surface) };
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: the staging texture is CPU-readable and `mapped` a valid place for the mapping.
    unsafe { gpu.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped)) }.map_err(os("map staging texture"))?;
    let (w, h) = (size.width as usize, size.height as usize);
    let pitch = mapped.RowPitch as usize;
    let rows = h + h / 2;
    let result = if mapped.pData.is_null() || pitch < w {
        Err(MediaError::Unsupported("staging texture not mapped"))
    } else {
        // SAFETY: the mapping holds `rows` rows (Y, then interleaved UV) of
        // `pitch` bytes and stays mapped until Unmap below.
        let src = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, pitch * (rows - 1) + w) };
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut max = 0u32;
        // SAFETY: `ptr` and `max` are valid places for the address and capacity.
        match unsafe { buffer.Lock(&raw mut ptr, Some(&raw mut max), None) } {
            Ok(()) if !ptr.is_null() && max as usize >= w * rows => {
                // SAFETY: the buffer is locked and at least `w * rows` bytes long.
                let dst = unsafe { std::slice::from_raw_parts_mut(ptr, w * rows) };
                for (row, out) in dst.chunks_exact_mut(w).enumerate() {
                    out.copy_from_slice(&src[row * pitch..row * pitch + w]);
                }
                // SAFETY: balances the Lock above.
                let _ = unsafe { buffer.Unlock() };
                // SAFETY: plain COM call; the length is within the buffer.
                unsafe { buffer.SetCurrentLength(u32::try_from(w * rows).unwrap_or(0)) }.map_err(os("buffer"))
            }
            Ok(()) => {
                // SAFETY: balances the Lock above.
                let _ = unsafe { buffer.Unlock() };
                Err(MediaError::Unsupported("encoder input buffer too small"))
            }
            Err(e) => Err(os("buffer lock")(e)),
        }
    };
    // SAFETY: balances the Map above.
    unsafe { gpu.context.Unmap(staging, 0) };
    result
}
