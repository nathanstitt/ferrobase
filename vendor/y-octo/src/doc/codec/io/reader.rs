use std::io::Error;

use super::*;

#[inline]
pub fn map_read_error(e: Error) -> JwstCodecError {
    JwstCodecError::IncompleteDocument(e.to_string())
}

pub trait CrdtReader {
    fn is_empty(&self) -> bool;
    fn len(&self) -> u64;
    fn read_var_u64(&mut self) -> JwstCodecResult<u64>;
    fn read_var_i32(&mut self) -> JwstCodecResult<i32>;
    /// Read a signed varInt in JavaScript's safe integer range.
    fn read_var_i64(&mut self) -> JwstCodecResult<i64>;
    /// Return the sign separately because an i32 cannot distinguish wire -0
    /// from 0. The default keeps existing readers compatible; wire readers that
    /// support signed zero must override it before the sign is lost in integer
    /// decoding.
    fn read_var_i32_with_sign(&mut self) -> JwstCodecResult<(i32, bool)> {
        let value = self.read_var_i32()?;
        Ok((value, value < 0))
    }
    // ferrobase patch (a): the `Any` varInt of lib0 has 53 bits; the same sign rule as above.
    fn read_var_i64_with_sign(&mut self) -> JwstCodecResult<(i64, bool)> { // ferrobase patch (a)
        let value = self.read_var_i64()?; // ferrobase patch (a)
        Ok((value, value < 0)) // ferrobase patch (a)
    } // ferrobase patch (a)
    fn read_var_string(&mut self) -> JwstCodecResult<String>;
    fn read_var_buffer(&mut self) -> JwstCodecResult<Vec<u8>>;
    fn read_u8(&mut self) -> JwstCodecResult<u8>;
    fn read_f32_be(&mut self) -> JwstCodecResult<f32>;
    fn read_f64_be(&mut self) -> JwstCodecResult<f64>;
    fn read_i64_be(&mut self) -> JwstCodecResult<i64>;

    fn read_info(&mut self) -> JwstCodecResult<u8>;
    fn read_item_id(&mut self) -> JwstCodecResult<Id>;
}

pub trait CrdtRead<R: CrdtReader> {
    fn read(reader: &mut R) -> JwstCodecResult<Self>
    where
        Self: Sized;
}
