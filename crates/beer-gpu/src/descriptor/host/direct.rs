//! Views made for table views a shader binds directly
//! (`BEER_DIRECT_BINDINGS`, `crate::draw`): null views of the shape the
//! shader declares, the shape a view's host view has, and writable buffer
//! views made raw. Nothing here runs without the switch: the shape of a
//! view is worked out from the view when it is bound this way, not kept at
//! every making of a slot.

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{HostHeap, View, host, make, neutral_for, null_uav_desc};

/// What marks a shape as that of an unordered access view: the bit, with
/// the shader's shape (`1, 2, 4, 6, 7, 10, 11`) below it.
pub(crate) const UAV_SHAPE: u8 = 0x40;

/// The shader's shape numbers (the DXIL resource kinds the translator
/// binds directly).
const TEXTURE_1D: u8 = 1;
const TEXTURE_2D: u8 = 2;
const TEXTURE_3D: u8 = 4;
const TEXTURE_CUBE: u8 = 5;
const TEXTURE_1D_ARRAY: u8 = 6;
const TEXTURE_2D_ARRAY: u8 = 7;
const TYPED_BUFFER: u8 = 10;
const RAW_BUFFER: u8 = 11;

impl HostHeap {
    /// Whether this is a sampler heap.
    pub(crate) fn is_sampler(&self) -> bool {
        self.sampler
    }

    /// [`HostHeap::make_held`], also giving the bytes a raw buffer view
    /// begins before the title's (what the shader adds to its offsets).
    pub(crate) fn make_held_shifted(&self, index: u32, view: &View) -> (Option<ID3D12Resource>, u32) {
        let at = self.cpu(index);
        let kept = make(view, at);
        let stand_in = if kept.is_none() { neutral_for(view, at) } else { None };
        let shift = kept.as_ref().map_or(0, |k| k.1);
        self.set_shift(index, shift);
        (kept.and_then(|k| k.0).or(stand_in), shift)
    }

    /// Makes slot `index` (a dynamic one) a shader view of nothing of
    /// `shape` (bit `0x80`: of integers): reads give zeros.
    pub(crate) fn null_srv_of_shape(&self, index: u32, shape: u8) {
        let base = shape & 0x3F;
        if base == RAW_BUFFER {
            self.null_raw_at(index);
            return;
        }
        let Some(host) = host() else { return };
        let integer = shape & 0x80 != 0;
        let format = match (base == TYPED_BUFFER, integer) {
            (true, true) => DXGI_FORMAT_R32G32B32A32_UINT,
            (true, false) => DXGI_FORMAT_R32G32B32A32_FLOAT,
            (false, true) => DXGI_FORMAT_R8G8B8A8_UINT,
            (false, false) => DXGI_FORMAT_R8G8B8A8_UNORM,
        };
        let (dimension, anonymous) = match base {
            TEXTURE_1D => (
                D3D12_SRV_DIMENSION_TEXTURE1D,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture1D: D3D12_TEX1D_SRV { MipLevels: 1, ..Default::default() } },
            ),
            TEXTURE_3D => (
                D3D12_SRV_DIMENSION_TEXTURE3D,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture3D: D3D12_TEX3D_SRV { MipLevels: 1, ..Default::default() } },
            ),
            TEXTURE_CUBE => (
                D3D12_SRV_DIMENSION_TEXTURECUBE,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    TextureCube: D3D12_TEXCUBE_SRV { MipLevels: 1, ..Default::default() },
                },
            ),
            TEXTURE_1D_ARRAY => (
                D3D12_SRV_DIMENSION_TEXTURE1DARRAY,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture1DArray: D3D12_TEX1D_ARRAY_SRV { MipLevels: 1, ArraySize: 1, ..Default::default() },
                },
            ),
            TEXTURE_2D_ARRAY => (
                D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_SRV { MipLevels: 1, ArraySize: 1, ..Default::default() },
                },
            ),
            TYPED_BUFFER => (
                D3D12_SRV_DIMENSION_BUFFER,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { NumElements: 1, ..Default::default() } },
            ),
            _ => (
                D3D12_SRV_DIMENSION_TEXTURE2D,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
            ),
        };
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: dimension,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: anonymous,
        };
        self.keep(index, None);
        self.set_shift(index, 0);
        // SAFETY: a slot of our heap; a view of no resource is allowed with
        // a description.
        unsafe { host.device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), self.cpu(index)) };
        crate::shows::wrote(self.cpu(index), None, "null");
    }

    /// Makes slot `index` (a dynamic one) an unordered access view of
    /// nothing of `shape` (the [`UAV_SHAPE`] bit and bit `0x80`, of
    /// integers, aside): reads give zeros, writes are dropped.
    pub(crate) fn null_uav_of_shape(&self, index: u32, shape: u8) {
        let base = shape & 0x3F;
        if base == RAW_BUFFER {
            self.null_raw_uav_at(index);
            return;
        }
        let Some(host) = host() else { return };
        let desc = if base == TYPED_BUFFER {
            D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: if shape & 0x80 != 0 {
                    DXGI_FORMAT_R32G32B32A32_UINT
                } else {
                    DXGI_FORMAT_R32G32B32A32_FLOAT
                },
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV { NumElements: 1, ..Default::default() },
                },
            }
        } else {
            null_uav_desc(Some(shape_uav_dimension(base).0 as u32))
        };
        self.keep(index, None);
        self.set_shift(index, 0);
        // SAFETY: a slot of our heap; a view of no resource is allowed with
        // a description.
        unsafe {
            host.device.CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None::<&ID3D12Resource>,
                Some(&desc),
                self.cpu(index),
            )
        };
        crate::shows::wrote(self.cpu(index), None, "null");
    }
}

/// The unordered access dimension of a shader's texture shape.
fn shape_uav_dimension(shape: u8) -> D3D12_UAV_DIMENSION {
    match shape & 0x3F {
        TEXTURE_1D => D3D12_UAV_DIMENSION_TEXTURE1D,
        TEXTURE_3D => D3D12_UAV_DIMENSION_TEXTURE3D,
        TEXTURE_1D_ARRAY => D3D12_UAV_DIMENSION_TEXTURE1DARRAY,
        TEXTURE_2D_ARRAY => D3D12_UAV_DIMENSION_TEXTURE2DARRAY,
        _ => D3D12_UAV_DIMENSION_TEXTURE2D,
    }
}

/// The shape of a buffer view of the title's description `words` (shader
/// or unordered access layout, `uav`): raw for the title's raw views and
/// structured ones (the host makes those raw), typed for the rest; 0 for
/// a view that is no buffer view.
fn buffer_shape(words: &[u32; 10], uav: bool) -> u8 {
    const RAW: u32 = 1;
    // (Stride and flags: words 7 and 8 of a shader view, 5 and 8 of an
    // unordered access view.)
    let (stride, flags) = if uav { (words[5], words[8]) } else { (words[7], words[8]) };
    let format = crate::resource::pc_format(words[0]);
    let raw = format == DXGI_FORMAT_R32_TYPELESS.0 as u32 && flags & RAW != 0;
    if raw || (format == DXGI_FORMAT_UNKNOWN.0 as u32 && stride > 0) {
        RAW_BUFFER
    } else if stride == 0 {
        TYPED_BUFFER
    } else {
        0
    }
}

/// The shape of a shader view of the title's description `words`.
fn srv_words_shape(words: &[u32; 10]) -> u8 {
    match D3D12_SRV_DIMENSION(words[1] as i32) {
        D3D12_SRV_DIMENSION_BUFFER => buffer_shape(words, false),
        D3D12_SRV_DIMENSION_TEXTURE1D => TEXTURE_1D,
        D3D12_SRV_DIMENSION_TEXTURE1DARRAY => TEXTURE_1D_ARRAY,
        D3D12_SRV_DIMENSION_TEXTURE2D => TEXTURE_2D,
        D3D12_SRV_DIMENSION_TEXTURE2DARRAY => TEXTURE_2D_ARRAY,
        D3D12_SRV_DIMENSION_TEXTURE3D => TEXTURE_3D,
        D3D12_SRV_DIMENSION_TEXTURECUBE => TEXTURE_CUBE,
        _ => 0,
    }
}

/// The shape of an unordered access view of the title's description
/// `words`, without the [`UAV_SHAPE`] bit.
fn uav_words_shape(words: &[u32; 10]) -> u8 {
    match D3D12_UAV_DIMENSION(words[1] as i32) {
        D3D12_UAV_DIMENSION_BUFFER => buffer_shape(words, true),
        D3D12_UAV_DIMENSION_TEXTURE1D => TEXTURE_1D,
        D3D12_UAV_DIMENSION_TEXTURE1DARRAY => TEXTURE_1D_ARRAY,
        D3D12_UAV_DIMENSION_TEXTURE2D => TEXTURE_2D,
        D3D12_UAV_DIMENSION_TEXTURE2DARRAY => TEXTURE_2D_ARRAY,
        D3D12_UAV_DIMENSION_TEXTURE3D => TEXTURE_3D,
        _ => 0,
    }
}

/// The shape of a view of a whole texture (a view with no description),
/// as the host views it.
fn texture_shape(texture: &ID3D12Resource) -> u8 {
    // SAFETY: a live texture.
    let desc = unsafe { texture.GetDesc() };
    let array = desc.DepthOrArraySize > 1;
    match desc.Dimension {
        D3D12_RESOURCE_DIMENSION_TEXTURE1D if array => TEXTURE_1D_ARRAY,
        D3D12_RESOURCE_DIMENSION_TEXTURE1D => TEXTURE_1D,
        D3D12_RESOURCE_DIMENSION_TEXTURE2D if desc.SampleDesc.Count > 1 => 0,
        D3D12_RESOURCE_DIMENSION_TEXTURE2D if array => TEXTURE_2D_ARRAY,
        D3D12_RESOURCE_DIMENSION_TEXTURE2D => TEXTURE_2D,
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => TEXTURE_3D,
        _ => 0,
    }
}

/// The shape the host view made of `view` has: the shader's shape number,
/// with [`UAV_SHAPE`] for an unordered access view; 0 for a view no
/// directly bound table view takes (a constant view, a sampler, a
/// multisampled texture, a structured view the host keeps structured).
pub(crate) fn view_shape(view: &View) -> u8 {
    match view {
        View::Shader(resource, words) => match words {
            Some(words) => srv_words_shape(words),
            None => crate::resource::host_copy(*resource as crate::object::This)
                .map_or(0, |copy| texture_shape(&copy.texture)),
        },
        View::Unordered(resource, _, words) => {
            let shape = match words {
                Some(words) => uav_words_shape(words),
                None => crate::resource::host_resource(*resource as crate::object::This).map_or(0, texture_shape),
            };
            if shape == 0 { 0 } else { UAV_SHAPE | shape }
        }
        View::Placed(unordered, _, desc) => {
            let words: &[u32; 10] = desc[..10].try_into().unwrap_or(&[0; 10]);
            if *unordered {
                let shape = uav_words_shape(words);
                if shape == 0 { 0 } else { UAV_SHAPE | shape }
            } else {
                srv_words_shape(words)
            }
        }
        View::Constant(..) | View::Sampler(_) | View::ConsoleSampler(_) => 0,
    }
}

/// A typed unordered access view of a buffer as a raw one over the same
/// bytes, for a shader that writes it as raw memory: `None` for any other
/// view, or a typed one whose elements are not whole words.
pub(crate) fn raw_uav_view(view: &View) -> Option<View> {
    const RAW: u32 = 1;
    let View::Unordered(resource, counter, Some(words)) = view else {
        return None;
    };
    if D3D12_UAV_DIMENSION(words[1] as i32) != D3D12_UAV_DIMENSION_BUFFER || buffer_shape(words, true) != TYPED_BUFFER {
        return None;
    }
    let (bytes, _) = crate::resource::element(crate::resource::pc_format(words[0]))?;
    if bytes == 0 || bytes % 4 != 0 {
        return None;
    }
    let words_each = bytes / 4;
    let first = (u64::from(words[2]) | u64::from(words[3]) << 32).checked_mul(words_each)?;
    let count = u32::try_from(u64::from(words[4]).checked_mul(words_each)?).ok()?;
    let mut raw = *words;
    raw[0] = DXGI_FORMAT_R32_TYPELESS.0 as u32;
    raw[2] = first as u32;
    raw[3] = (first >> 32) as u32;
    raw[4] = count;
    raw[8] |= RAW;
    Some(View::Unordered(*resource, *counter, Some(raw)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn srv(dimension: D3D12_SRV_DIMENSION, format: DXGI_FORMAT, stride: u32, flags: u32) -> [u32; 10] {
        let mut w = [0; 10];
        w[0] = format.0 as u32;
        w[1] = dimension.0 as u32;
        w[7] = stride;
        w[8] = flags;
        w
    }

    #[test]
    fn shader_views_take_the_shape_of_their_dimension() {
        let shape = |w| view_shape(&View::Shader(0, Some(w)));
        assert_eq!(shape(srv(D3D12_SRV_DIMENSION_TEXTURE2D, DXGI_FORMAT_R8G8B8A8_UNORM, 0, 0)), TEXTURE_2D);
        assert_eq!(shape(srv(D3D12_SRV_DIMENSION_TEXTURE2DARRAY, DXGI_FORMAT_R8G8B8A8_UNORM, 0, 0)), TEXTURE_2D_ARRAY);
        assert_eq!(shape(srv(D3D12_SRV_DIMENSION_TEXTURECUBE, DXGI_FORMAT_R8G8B8A8_UNORM, 0, 0)), TEXTURE_CUBE);
        assert_eq!(shape(srv(D3D12_SRV_DIMENSION_TEXTURE3D, DXGI_FORMAT_R8G8B8A8_UNORM, 0, 0)), TEXTURE_3D);
        assert_eq!(shape(srv(D3D12_SRV_DIMENSION_TEXTURE2DMS, DXGI_FORMAT_R8G8B8A8_UNORM, 0, 0)), 0);
        // Raw and structured buffer views are raw on the host; typed ones typed.
        assert_eq!(shape(srv(D3D12_SRV_DIMENSION_BUFFER, DXGI_FORMAT_R32_TYPELESS, 0, 1)), RAW_BUFFER);
        assert_eq!(shape(srv(D3D12_SRV_DIMENSION_BUFFER, DXGI_FORMAT_UNKNOWN, 16, 0)), RAW_BUFFER);
        assert_eq!(shape(srv(D3D12_SRV_DIMENSION_BUFFER, DXGI_FORMAT_R32G32B32A32_FLOAT, 0, 0)), TYPED_BUFFER);
        assert_eq!(view_shape(&View::Constant(0x1000, 256)), 0);
    }

    #[test]
    fn writable_views_carry_the_uav_bit() {
        let mut w = [0; 10];
        w[1] = D3D12_UAV_DIMENSION_TEXTURE2D.0 as u32;
        assert_eq!(view_shape(&View::Unordered(0, 0, Some(w))), UAV_SHAPE | TEXTURE_2D);
        w[1] = D3D12_UAV_DIMENSION_BUFFER.0 as u32;
        w[0] = DXGI_FORMAT_R32_UINT.0 as u32;
        assert_eq!(view_shape(&View::Unordered(0, 0, Some(w))), UAV_SHAPE | TYPED_BUFFER);
        w[0] = DXGI_FORMAT_R32_TYPELESS.0 as u32;
        w[8] = 1;
        assert_eq!(view_shape(&View::Unordered(0, 0, Some(w))), UAV_SHAPE | RAW_BUFFER);
    }

    #[test]
    fn a_typed_writable_buffer_view_becomes_raw_over_the_same_bytes() {
        let mut w = [0; 10];
        w[0] = DXGI_FORMAT_R32G32_UINT.0 as u32;
        w[1] = D3D12_UAV_DIMENSION_BUFFER.0 as u32;
        w[2] = 3;
        w[4] = 10;
        let Some(View::Unordered(_, _, Some(raw))) = raw_uav_view(&View::Unordered(7, 0, Some(w))) else {
            panic!("not made raw");
        };
        assert_eq!(raw[0], DXGI_FORMAT_R32_TYPELESS.0 as u32);
        assert_eq!((raw[2], raw[4], raw[8] & 1), (6, 20, 1));
        assert_eq!(view_shape(&View::Unordered(7, 0, Some(raw))), UAV_SHAPE | RAW_BUFFER);
        // Elements smaller than a word cannot be.
        w[0] = DXGI_FORMAT_R16_UINT.0 as u32;
        assert!(raw_uav_view(&View::Unordered(7, 0, Some(w))).is_none());
    }
}
