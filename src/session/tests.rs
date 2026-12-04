use super::*;

#[test]
fn public_key_with_leading_zero_bytes_is_padded() {
    // A public key far below 2^1016 has leading zero bytes in a 128-byte encoding.
    let keypair = Keypair {
        private: BigUint::from_u64(9).unwrap(),
        public: powm(&DH_GENERATOR, &BigUint::from_u64(9).unwrap(), &DH_PRIME),
    };
    assert_eq!(keypair.public.to_bytes_be(), vec![0x02, 0x00]);

    let sent = keypair.public_bytes();
    assert_eq!(sent.len(), DH_KEY_BYTES);
    assert!(sent[..DH_KEY_BYTES - 2].iter().all(|&b| b == 0));
    assert_eq!(&sent[DH_KEY_BYTES - 2..], &[0x02, 0x00]);
    assert_eq!(BigUint::from_bytes_be(&sent), keypair.public);
}

#[test]
fn full_size_public_key_is_unchanged() {
    let keypair = Keypair::generate();
    let sent = keypair.public_bytes();
    assert_eq!(sent.len(), DH_KEY_BYTES);
    assert_eq!(BigUint::from_bytes_be(&sent), keypair.public);
}

#[test]
fn both_sides_derive_the_same_key() {
    let client = Keypair::generate();
    let server = Keypair::generate();
    let server_public = BigUint::from_bytes_be(&server.public_bytes());
    let client_public = BigUint::from_bytes_be(&client.public_bytes());
    assert_eq!(
        client.derive_shared(&server_public),
        server.derive_shared(&client_public)
    );
}
