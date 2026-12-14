//! Fact B3 of part 1e-6: the STREAM construction of `aead-stream` over XChaCha20-Poly1305.

use aead_stream::{DecryptorBE32, EncryptorBE32, Key, Nonce, StreamBE32};
use chacha20poly1305::XChaCha20Poly1305;

type Stream = StreamBE32<XChaCha20Poly1305>;

fn key_bytes() -> [u8; 32] {
    std::array::from_fn(|i| u8::try_from(i).unwrap())
}

fn encryptor() -> EncryptorBE32<XChaCha20Poly1305> {
    let key = key_bytes();
    let prefix = [0x42u8; 19];
    let key = <&Key<XChaCha20Poly1305>>::try_from(&key[..]).unwrap();
    let prefix = <&Nonce<XChaCha20Poly1305, Stream>>::try_from(&prefix[..]).unwrap();
    EncryptorBE32::new(key, prefix)
}

fn decryptor() -> DecryptorBE32<XChaCha20Poly1305> {
    let key = key_bytes();
    let prefix = [0x42u8; 19];
    let key = <&Key<XChaCha20Poly1305>>::try_from(&key[..]).unwrap();
    let prefix = <&Nonce<XChaCha20Poly1305, Stream>>::try_from(&prefix[..]).unwrap();
    DecryptorBE32::new(key, prefix)
}

fn two_ciphertexts() -> (Vec<u8>, Vec<u8>) {
    let mut encryptor = encryptor();
    let mut first = b"chunk-0".to_vec();
    encryptor.encrypt_next_in_place(b"ad", &mut first).unwrap();
    let mut last = b"end".to_vec();
    encryptor.encrypt_last_in_place(b"ad", &mut last).unwrap();
    (first, last)
}

fn hex8(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&bytes[..8])
}

#[test]
fn b3_stream_be32_of_xchacha() {
    let (first, last) = two_ciphertexts();
    assert_eq!(first.len(), 7 + 16);
    assert_eq!(last.len(), 3 + 16);
    // The known answer (fact B3): the first 8 bytes of each ciphertext.
    assert_eq!(hex8(&first), "08fc5185cca118a2");
    assert_eq!(hex8(&last), "d7ee064ea0b74c4e");

    // In order.
    let mut decryptor = decryptor();
    let mut buffer = first.clone();
    decryptor.decrypt_next_in_place(b"ad", &mut buffer).unwrap();
    assert_eq!(buffer, b"chunk-0");
    let mut buffer = last.clone();
    decryptor.decrypt_last_in_place(b"ad", &mut buffer).unwrap();
    assert_eq!(buffer, b"end");

    // The second as a `next` chunk.
    let mut decryptor_b = self::decryptor();
    let mut buffer = first.clone();
    decryptor_b.decrypt_next_in_place(b"ad", &mut buffer).unwrap();
    let mut buffer = last.clone();
    assert!(decryptor_b.decrypt_next_in_place(b"ad", &mut buffer).is_err());

    // The first as the `last` chunk.
    let mut buffer = first.clone();
    assert!(self::decryptor().decrypt_last_in_place(b"ad", &mut buffer).is_err());

    // The two in the other order.
    let mut decryptor_c = self::decryptor();
    let mut buffer = last.clone();
    assert!(decryptor_c.decrypt_next_in_place(b"ad", &mut buffer).is_err());
    let mut decryptor_d = self::decryptor();
    let mut buffer = first.clone();
    assert!(decryptor_d.decrypt_next_in_place(b"ae", &mut buffer).is_err());

    // Other associated data on each.
    let mut buffer = first.clone();
    assert!(self::decryptor().decrypt_next_in_place(b"ae", &mut buffer).is_err());
    let mut decryptor_e = self::decryptor();
    let mut buffer = first.clone();
    decryptor_e.decrypt_next_in_place(b"ad", &mut buffer).unwrap();
    let mut buffer = last.clone();
    assert!(decryptor_e.decrypt_last_in_place(b"ae", &mut buffer).is_err());
}
