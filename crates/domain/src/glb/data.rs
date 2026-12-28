//! Validate ranges against the declared view, never against neighbouring data.
use super::*;
use GlbIoError::{Malformed, Unsupported};

#[derive(Clone, Copy, PartialEq)]
enum Usage {
    Image,
    Attribute,
    Index,
}

pub(super) struct View<'a> {
    data: &'a [u8],
    usage: Option<Usage>,
    offset: usize,
    stride: Option<usize>,
    target: Option<usize>,
}
impl<'a> View<'a> {
    pub fn new(v: &Json, bin: &'a [u8]) -> Result<Self> {
        let o = obj(v, "bufferView")?;
        if o.contains_key("extensions") {
            return Err(Unsupported("bufferView extension"));
        }
        let offset = optional(o, "byteOffset")?.unwrap_or(0);
        let len = id(o, "byteLength")?;
        let stride = optional(o, "byteStride")?;
        let target = optional(o, "target")?;
        if id(o, "buffer")? != 0
            || len == 0
            || !matches!(target, None | Some(34962 | 34963))
            || stride.is_some_and(|n| !(4..=252).contains(&n) || n % 4 != 0)
        {
            return Err(Malformed("bufferView layout"));
        }
        Ok(Self {
            usage: None,
            data: &bin[checked_range(offset, len, bin.len())?],
            offset,
            stride,
            target,
        })
    }
    fn claim(&mut self, usage: Usage) -> Result<()> {
        if let Some(prev) = self.usage.replace(usage)
            && (prev != usage || (usage == Usage::Attribute && self.stride.is_none()))
        {
            return Err(Malformed("incompatible shared bufferView"));
        }
        Ok(())
    }
    pub fn image(&mut self) -> Result<&'a [u8]> {
        if self.target.is_some() || self.stride.is_some() {
            return Err(Malformed("image view"));
        }
        self.claim(Usage::Image)?;
        Ok(self.data)
    }
}

pub(super) struct Accessor<'a> {
    data: &'a [u8],
    pub count: usize,
    stride: usize,
    component: usize,
    dimensions: usize,
    bounded: bool,
}
impl<'a> Accessor<'a> {
    pub fn new(value: &Json, views: &mut [View<'a>]) -> Result<Self> {
        let o = obj(value, "accessor")?;
        if o.contains_key("sparse") {
            return Err(Unsupported("sparse accessor"));
        }
        let view = views
            .get_mut(id(o, "bufferView")?)
            .ok_or(Malformed("accessor view"))?;
        let normalized = match o.get("normalized") {
            None => false,
            Some(Json::Bool(b)) => *b,
            _ => return Err(Malformed("normalized")),
        };
        let component = id(o, "componentType")?;
        let dimensions = match (strv(req(o, "type")?, "type")?, component, normalized) {
            ("VEC3", 5126, false) => 3,
            ("VEC2", 5126, false) | ("VEC2", 5121 | 5123, true) => 2,
            ("SCALAR", 5121 | 5123 | 5125, false) => 1,
            _ => return Err(Malformed("accessor type, normalization or component")),
        };
        let width = match component {
            5121 => 1,
            5123 => 2,
            _ => 4,
        };
        let size = dimensions * width;
        let offset = optional(o, "byteOffset")?.unwrap_or(0);
        let stride = view.stride.unwrap_or(size);
        let count = id(o, "count")?;
        if count == 0
            || stride < size
            || offset % width != 0
            || (view.offset + offset) % width != 0
            || (dimensions == 1 && (view.stride.is_some() || view.target == Some(34962)))
            || (dimensions > 1
                && (offset % 4 != 0 || stride % 4 != 0 || view.target == Some(34963)))
        {
            return Err(Malformed("accessor alignment, stride or target"));
        }
        view.claim(if dimensions == 1 {
            Usage::Index
        } else {
            Usage::Attribute
        })?;
        let span = (count - 1)
            .checked_mul(stride)
            .and_then(|x| x.checked_add(size))
            .ok_or(Malformed("accessor length"))?;
        let data = &view.data[checked_range(offset, span, view.data.len())?];
        let bounded = o.contains_key("min") && o.contains_key("max");
        let a = Self {
            data,
            count,
            stride,
            component,
            dimensions,
            bounded,
        };
        // Validate all rows (including unreferenced ones) and check bounds
        // before normalization. Integer extrema must not pass through f32.
        let mut low = [f64::INFINITY; 3];
        let mut high = [f64::NEG_INFINITY; 3];
        for i in 0..count {
            for j in 0..dimensions {
                let n = a.raw(i, j)?;
                low[j] = low[j].min(n);
                high[j] = high[j].max(n);
            }
        }
        for (key, actual) in [("min", low), ("max", high)] {
            if let Some(v) = o.get(key) {
                for (declared, found) in vecf(v, dimensions, key)?.into_iter().zip(actual) {
                    let rounded = if component == 5126 {
                        f64::from(declared as f32)
                    } else {
                        declared
                    };
                    if rounded != found {
                        return Err(Malformed("accessor bounds"));
                    }
                }
            }
        }
        Ok(a)
    }
    fn raw(&self, i: usize, j: usize) -> Result<f64> {
        let p = &self.data[i * self.stride..];
        let n = match self.component {
            5121 => f64::from(p[j]),
            5123 => f64::from(u16::from_le_bytes(p[2 * j..2 * j + 2].try_into().unwrap())),
            5125 => f64::from(u32le(p, 0)?),
            _ => f64::from(f32::from_le_bytes(p[4 * j..4 * j + 4].try_into().unwrap())),
        };
        if !n.is_finite() {
            return Err(Malformed("non-finite accessor"));
        }
        Ok(n)
    }
    pub fn attribute(&self, dimensions: usize) -> Result<&Self> {
        if self.dimensions != dimensions {
            return Err(Malformed("attribute type"));
        }
        Ok(self)
    }
    pub fn position(&self) -> Result<&Self> {
        if !self.bounded {
            return Err(Malformed("missing POSITION bounds"));
        }
        self.attribute(3)
    }
    pub fn row<const N: usize>(&self, i: usize) -> Result<[f32; N]> {
        if i >= self.count || self.dimensions != N {
            return Err(Malformed("attribute index"));
        }
        let divisor = match self.component {
            5121 => 255.,
            5123 => 65535.,
            _ => 1.,
        };
        let mut values = [0.; N];
        for (j, value) in values.iter_mut().enumerate() {
            *value = (self.raw(i, j)? / divisor) as f32
        }
        Ok(values)
    }
    pub fn vertex(&self, i: usize) -> Result<u32> {
        if self.dimensions != 1 || i >= self.count {
            return Err(Malformed("indices"));
        }
        let p = &self.data[i * self.stride..];
        let (v, restart) = match self.component {
            5121 => (u32::from(p[0]), 255),
            5123 => (
                u32::from(u16::from_le_bytes(p[..2].try_into().unwrap())),
                65535,
            ),
            _ => (u32le(p, 0)?, u32::MAX),
        };
        if v == restart {
            return Err(Malformed("primitive restart index"));
        }
        Ok(v)
    }
}
