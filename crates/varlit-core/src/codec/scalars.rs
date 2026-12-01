// Codecs of unit, integer, bool and floating-point values.

// Included by `codec.rs`, whose module it shares.

impl VarlitEncode for () {
    const WIRE_TYPE: WireType = WireType::Unit;
    const SCHEMA_ID: u64 = leaf_schema_id(b"unit");

    fn encode_varlit(&self, _encoder: &mut Encoder) -> Result<()> {
        Ok(())
    }
}

impl VarlitDecode for () {
    const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec {
        invariant: std::marker::PhantomData,
        callback_free: true,
    });
    const WIRE_TYPE: WireType = WireType::Unit;
    const SCHEMA_ID: u64 = leaf_schema_id(b"unit");

    fn decode_varlit(_decoder: &mut Decoder<'_>) -> Result<Self> {
        Ok(())
    }
}

macro_rules! unsigned {
    ($ty:ty, $wire:ident, $write:ident, $read:ident) => {
        impl VarlitEncode for $ty {
            const WIRE_TYPE: WireType = WireType::$wire;
            const SCHEMA_ID: u64 = leaf_schema_id(stringify!($ty).as_bytes());

            fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
                encoder.$write(*self);
                Ok(())
            }

            fn __varlit_encode_slice(values: &[Self], encoder: &mut Encoder) -> Result<()> {
                encoder.write_fixed_slice(values, <$ty>::to_le_bytes, <$ty>::to_be_bytes);
                Ok(())
            }
        }

        impl VarlitDecode for $ty {
            const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec {
                invariant: std::marker::PhantomData,
                callback_free: true,
            });
            const WIRE_TYPE: WireType = WireType::$wire;
            const SCHEMA_ID: u64 = leaf_schema_id(stringify!($ty).as_bytes());

            #[inline]
            fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
                decoder.$read()
            }

            fn decode_array<const N: usize>(decoder: &mut Decoder<'_>) -> Result<[Self; N]> {
                decode_fixed_array(decoder, 0, <$ty>::from_le_bytes, <$ty>::from_be_bytes)
            }
        }
    };
}

macro_rules! signed {
    ($ty:ty, $wire:ident, $uty:ty, $write:ident, $read:ident) => {
        impl VarlitEncode for $ty {
            const WIRE_TYPE: WireType = WireType::$wire;
            const SCHEMA_ID: u64 = leaf_schema_id(stringify!($ty).as_bytes());

            fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
                encoder.$write(*self as $uty);
                Ok(())
            }

            fn __varlit_encode_slice(values: &[Self], encoder: &mut Encoder) -> Result<()> {
                encoder.write_fixed_slice(values, <$ty>::to_le_bytes, <$ty>::to_be_bytes);
                Ok(())
            }
        }

        impl VarlitDecode for $ty {
            const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec {
                invariant: std::marker::PhantomData,
                callback_free: true,
            });
            const WIRE_TYPE: WireType = WireType::$wire;
            const SCHEMA_ID: u64 = leaf_schema_id(stringify!($ty).as_bytes());

            #[inline]
            fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
                Ok(decoder.$read()? as Self)
            }

            fn decode_array<const N: usize>(decoder: &mut Decoder<'_>) -> Result<[Self; N]> {
                decode_fixed_array(decoder, 0, <$ty>::from_le_bytes, <$ty>::from_be_bytes)
            }
        }
    };
}

impl VarlitEncode for u8 {
    const WIRE_TYPE: WireType = WireType::U8;
    const SCHEMA_ID: u64 = leaf_schema_id(b"u8");

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        encoder.write_u8(*self);
        Ok(())
    }

    fn __varlit_encode_slice(values: &[Self], encoder: &mut Encoder) -> Result<()> {
        encoder.write_fixed_slice(values, |v| [v], |v| [v]);
        Ok(())
    }
}

impl VarlitDecode for u8 {
    const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec {
        invariant: std::marker::PhantomData,
        callback_free: true,
    });
    const WIRE_TYPE: WireType = WireType::U8;
    const SCHEMA_ID: u64 = leaf_schema_id(b"u8");

    #[inline]
    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        decoder.read_u8()
    }

    fn decode_array<const N: usize>(decoder: &mut Decoder<'_>) -> Result<[Self; N]> {
        decoder.preflight_count(N, 1, 1, "array")?;
        if N <= ARRAY_STACK_DECODE_BUDGET {
            decode_byte_array_on_stack(decoder)
        } else {
            // Keep large array temporaries behind the fallible heap reservation.
            decode_array_on_heap(decoder)
        }
    }
}
unsigned!(u16, U16, write_u16, read_u16);
unsigned!(u32, U32, write_u32, read_u32);
unsigned!(u64, U64, write_u64, read_u64);
unsigned!(u128, U128, write_u128, read_u128);
signed!(i8, I8, u8, write_u8, read_u8);
signed!(i16, I16, u16, write_u16, read_u16);
signed!(i32, I32, u32, write_u32, read_u32);
signed!(i64, I64, u64, write_u64, read_u64);
signed!(i128, I128, u128, write_u128, read_u128);

impl VarlitEncode for bool {
    const WIRE_TYPE: WireType = WireType::Bool;
    const SCHEMA_ID: u64 = leaf_schema_id(b"bool");

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        encoder.write_u8(u8::from(*self));
        Ok(())
    }

    fn __varlit_encode_slice(values: &[Self], encoder: &mut Encoder) -> Result<()> {
        encoder.write_fixed_slice(values, |v| [u8::from(v)], |v| [u8::from(v)]);
        Ok(())
    }
}

impl VarlitDecode for bool {
    const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec {
        invariant: std::marker::PhantomData,
        callback_free: true,
    });
    const WIRE_TYPE: WireType = WireType::Bool;
    const SCHEMA_ID: u64 = leaf_schema_id(b"bool");

    #[inline]
    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        match decoder.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::InvalidCanonicalEncoding(
                "boolean value must be 0 or 1",
            )),
        }
    }

    fn decode_array<const N: usize>(decoder: &mut Decoder<'_>) -> Result<[Self; N]> {
        decoder.preflight_count(N, 1, size_of::<bool>(), "array")?;
        let bytes = decoder.read_fixed_run(N, 1, "array")?;
        check_bool_bytes(bytes)?;
        if size_of::<Option<bool>>().saturating_mul(N) <= ARRAY_STACK_DECODE_BUDGET {
            let mut out = [false; N];
            for (slot, &byte) in out.iter_mut().zip(bytes) {
                *slot = byte == 1;
            }
            Ok(out)
        } else {
            let mut values = Vec::new();
            values
                .try_reserve_exact(N)
                .map_err(|_| Error::AllocationFailed {
                    resource: "array",
                    requested: allocation_request::<bool>(N),
                })?;
            values.extend(bytes.iter().map(|&byte| byte == 1));
            values.try_into().map_err(|_| Error::UnexpectedEof)
        }
    }
}

impl VarlitEncode for f32 {
    const WIRE_TYPE: WireType = WireType::F32;
    const SCHEMA_ID: u64 = leaf_schema_id(b"f32");

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        encoder.write_u32(self.to_bits());
        Ok(())
    }

    fn __varlit_encode_slice(values: &[Self], encoder: &mut Encoder) -> Result<()> {
        encoder.write_fixed_slice(values, f32::to_le_bytes, f32::to_be_bytes);
        Ok(())
    }
}

impl VarlitDecode for f32 {
    const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec {
        invariant: std::marker::PhantomData,
        callback_free: true,
    });
    const WIRE_TYPE: WireType = WireType::F32;
    const SCHEMA_ID: u64 = leaf_schema_id(b"f32");

    #[inline]
    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        Ok(Self::from_bits(decoder.read_u32()?))
    }

    fn decode_array<const N: usize>(decoder: &mut Decoder<'_>) -> Result<[Self; N]> {
        decode_fixed_array(decoder, 0.0, f32::from_le_bytes, f32::from_be_bytes)
    }
}

impl VarlitEncode for f64 {
    const WIRE_TYPE: WireType = WireType::F64;
    const SCHEMA_ID: u64 = leaf_schema_id(b"f64");

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        encoder.write_u64(self.to_bits());
        Ok(())
    }

    fn __varlit_encode_slice(values: &[Self], encoder: &mut Encoder) -> Result<()> {
        encoder.write_fixed_slice(values, f64::to_le_bytes, f64::to_be_bytes);
        Ok(())
    }
}

impl VarlitDecode for f64 {
    const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec {
        invariant: std::marker::PhantomData,
        callback_free: true,
    });
    const WIRE_TYPE: WireType = WireType::F64;
    const SCHEMA_ID: u64 = leaf_schema_id(b"f64");

    #[inline]
    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        Ok(Self::from_bits(decoder.read_u64()?))
    }

    fn decode_array<const N: usize>(decoder: &mut Decoder<'_>) -> Result<[Self; N]> {
        decode_fixed_array(decoder, 0.0, f64::from_le_bytes, f64::from_be_bytes)
    }
}

/// `zerocopy::byteorder` numbers, the fields a raw zero-copy type is built
/// from so that it is viewed on every host: alignment 1 and a stated byte
/// order. Each is stored exactly as the number it holds (the same wire type
/// and schema id as the plain integer or float), so switching a field between
/// `u32` and `U32<LE>` changes neither the file nor the schema; the byte order
/// a field states is how it is held in memory, and the file's own order still
/// governs the encoding.
#[cfg(feature = "zero-copy")]
macro_rules! byteorder_codec {
    ($($wrapper:ident => $plain:ty, $read:ident, $from:expr);+ $(;)?) => {$(
        impl<O: zerocopy::byteorder::ByteOrder> VarlitEncode for zerocopy::byteorder::$wrapper<O> {
            const WIRE_TYPE: WireType = <$plain as VarlitEncode>::WIRE_TYPE;
            const SCHEMA_ID: u64 = <$plain as VarlitEncode>::SCHEMA_ID;

            fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
                self.get().encode_varlit(encoder)
            }
        }

        impl<O: zerocopy::byteorder::ByteOrder> VarlitDecode for zerocopy::byteorder::$wrapper<O> {
            // Library-owned and decoded by the plain number's codec: it calls
            // no user code.
            const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec {
                invariant: std::marker::PhantomData,
                callback_free: true,
            });
            const WIRE_TYPE: WireType = <$plain as VarlitDecode>::WIRE_TYPE;
            const SCHEMA_ID: u64 = <$plain as VarlitDecode>::SCHEMA_ID;

            // Read as the plain number's codec reads it, without dispatching
            // through another codec.
            #[inline]
            fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
                let from: fn(_) -> $plain = $from;
                Ok(Self::new(from(decoder.$read()?)))
            }
        }

        impl<O: zerocopy::byteorder::ByteOrder> VarlitEmpty for zerocopy::byteorder::$wrapper<O> {
            #[inline]
            fn empty() -> Self {
                Self::new(<$plain as VarlitEmpty>::empty())
            }
        }
    )+};
}
#[cfg(feature = "zero-copy")]
byteorder_codec!(
    U16 => u16, read_u16, |v| v;
    U32 => u32, read_u32, |v| v;
    U64 => u64, read_u64, |v| v;
    U128 => u128, read_u128, |v| v;
    I16 => i16, read_u16, |v: u16| v as i16;
    I32 => i32, read_u32, |v: u32| v as i32;
    I64 => i64, read_u64, |v: u64| v as i64;
    I128 => i128, read_u128, |v: u128| v as i128;
    F32 => f32, read_u32, f32::from_bits;
    F64 => f64, read_u64, f64::from_bits;
);
