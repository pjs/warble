// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Checks the libraries behind the signatures and the key exchange against what NIST expects and against other
//! implementations, so that a mistake in one of them doesn't go unnoticed.

use aws_lc_rs::digest::{SHA384, digest};
use aws_lc_rs::kem::{DecapsulationKey, EncapsulationKey, ML_KEM_1024};
use aws_lc_rs::signature::{KeyPair, ML_DSA_87, ML_DSA_87_SIGNING, ParsedPublicKey, PqdsaKeyPair, PqdsaVerifier};
use data_encoding::HEXLOWER;
use fips205::slh_dsa_sha2_256s as other;
use fips205::traits::{SerDes, Signer, Verifier};
use libcrux_ml_dsa::ml_dsa_87;
use libcrux_ml_kem::mlkem1024;
use slh_dsa::{ParameterSet, Sha2_192s, Sha2_256f, Sha2_256s, Signature, SigningKey, VerifyingKey};

/// A case of NIST's: its number, the secret key, the random part if there is one, the message, and the SHA-384 of the
/// signature.
type Case = (u32, &'static str, &'static str, &'static str, &'static str);

// From SLH-DSA-sigGen-FIPS205 in https://github.com/usnistgov/ACVP-Server, the ones with short messages. NIST has none for
// SLH-DSA-SHA2-256s there. These two share everything with it: one the hash functions and their length, the other the shape.
#[rustfmt::skip]
const SHA2_192S: &[Case] = &[
    (2,
        "0d4187adcebdd29a9607e16dba45b2793827d1687de52ae61a8f6c8867e2aa82615eaec7daa384ab7e65261b654e6ea7\
         ebcf2d3de90fc64c531dc283f9d5d7e95e12fbb78cc7b089ad60e8e0dadce09e699a8c9ce9038f9a331dc6fd42513d9a",
        "",
        "bfca",
        "6512d9d6052c458a34ab98b77aea894cb14d84dd6dfb3c02efae39ee37d2c79a14b982243667bde39db68c21f9adcfb0"),
    (5,
        "0de4c439201a77eb8dec96fdf0043f0fc8e2e8c418fc8b0be00c9aaa900bc47a9c773fc5af740a093870e4b5605bde04\
         abc83c22f3e7ccce2b13818ce514efa6461b6bc4e83134be1fa7a14864bb6530aea87009999a5ba74060f2664a63f865",
        "",
        "54",
        "eea377c4de1aa53829bc038048a24c893277ac73be6162005b2ac1c3b3fb6a567e8997b9afccb9824f8e4ff544f93904"),
    (50,
        "c3a080caf3eea83d4d2580608504657beb716b329b2cdc26d164444f583aed3754e6a11ba57b2f1ba4032c193a0608ca\
         9c32800530695f624ed136642ad1693ca5c307116b885c1de4f1f0f05c9415b9e970fab3d68fb90a1eaa669c54cb7347",
        "00f0bccfb168d56b149398a4bc1c35a386734746ddbb99c1",
        "8e",
        "7459773c9088a97509e18732f2fa2bf9a2e77d859d2f29b7ada5747d7a9af9706dff9c191d94e0835027a2a5dcba3a03"),
    (51,
        "290f207d083a42336c4d91896f3c8b27a49346503184a6e5f4bfac11795f2b9c7ced5c912912b41864fdf95a40248ebd\
         d6db237fd556d78e2d495322c1745b96c55871670cc73f12a7cce2723b7505bd70ffa3039ed93a332420b55d31d393fb",
        "485a2ce836924c5ca7fcf0321b2d2fcf101796c0516bbd54",
        "d579",
        "4beb1b7488a1a54b66bcd3aa34ca4f8ce2810507deab441791ae9f799200aae8d5c5fdbdf329d19eb56a9dc7634793cd"),
];

#[rustfmt::skip]
const SHA2_256F: &[Case] = &[
    (10,
        "d30b15cca47c0343699ca9f79fa1c3ec0e7fcfa13e7e2060f9b58ec629daa85d4a2d1112c3e5710cb49faf3499a841b1c624d0a2fea6d4af6127b72a29ec5538\
         9d4e64d1b81d38b6889e716d8af3b5de72c79d0222f0409c35e355e34b06aa15b93230ae7e14c23bb69a3443c2e79bef0d05d0217abd184a77d60332c40cb348",
        "",
        "964f",
        "76cb0ec441228ccbf5cf878eda6152f8e3e365b12e94ce98a970fb389c9a0738fc534775f2929055b98c633b52c5d092"),
    (12,
        "a6bf226c31c203276be4ee7cc025ff2ccff5eb7e56f74201e5e296df30a43a01de78b0d3db09395612dc12672880735fe4710e3f9f3f722f1c4ce7e1b8544a7b\
         7e4871dda761426d693f97a2f9d2de92192b44af0a9008b245ee3d9634db5083e04f40147b963edd14560f61f9c04aaccbbc0485229ffa8b368384502242d8d2",
        "",
        "59",
        "29fe7202b07daae12d573719d751ecf1277bf9502b4eb760df75c3f47a195b5cf41f28a738d475296e816125d3aadda9"),
    (57,
        "7a533c950ca09b78ae0e64776ca4cc462c04d9e8ddd31543883f9bf30862c5ae06f333fa5890b3b74946701e5f9959f1ec3842fb283613529c97969fbe6788c6\
         1ea23f06eb071d41565cf3a33b1ab46235b3e52e64190734af8d4572601658c2420f2591f6929cbb09ce7429236a9902008bb51e371a6ddd959d76990ff32dcb",
        "f5a8a13d541ec0fcce63b71846f55a00d11be156162beaccac7ad82ca2662f20",
        "bddc",
        "d383108e56f987c5be738cef23c03140170a1cf72ea3d1e2bc392c34ab9b034b90e9091c7638faba86455f09f3b87f38"),
    (58,
        "b1ed3b7f0cd0cdf4e6aa612bcfa1a0ffa7334b580828d744ccbd9efd6d8269f7084cb0cd30789cbf964f9b946cbdcb19983f85ae640dc75cdfb71eac44865d11\
         ac1187a50f84f00d751d807db4f2378d6f3746546472c2e9e0fbefc4faf676ea629c7f31d141c32b3588a96ebfc0ad4a34ea8aba16876593b5435cca8805008d",
        "623aeb6bd4ed8159698a98bd96a209647942eb29d182dccf2ad3458e3779047a",
        "7b",
        "39e82744b20d93f2c074875f690b3f52bd9f9ef1275be1bf1d995d33e265108bf645ece1408f234f2517f9c2a7e4427c"),
    (59,
        "902b6c9c68b266127da34c7fdd41377cc8bca7ef52f8f7f084db0c9bd77fb19784e8725a35c5020d4bd2ef8469df3bcdcd2d851a42f7b7263412746856662178\
         b4daddae66481b4f890bc28d609be4388c626154c7b60c2508606641cdd968cb9fbc62e53c2490a4611c0b05d2601c5b4e4abb91427c5826b556c35113ff03b8",
        "485afa1d257e4f5c09f687d775fc39a0acf60a387743d6da668c5fabb27673cf",
        "51ccc6a15b0489751dd81339e83c0141ad4ce708fe734556ccc8a0f22883ea90dd34bbdf83e5c9b0c4a563984ec4b824cd34\
         1fc20f8fcb0cac498625b54e1b807062fea061cf76cd0ef797c980f29f53ed554043045af2dbd51caff9b2d7a85c6fe38aee\
         17a57a0e78231d026ba0295b4239fc5daa8a63fb501646dbddeff02bfa0269a94de28de9b3ebce685643f11bf78ce8a303a3\
         5ed98cd7d0a58f2df9478c73465dbc21e72bddff000964f0d321bbd608d7377c9e406026cb350d6be9b4f432592964adf200\
         631f20a1e3bfff570dde1079e1ee7ae59cab0aae224b4bfea1e4c86348e0ffcc4feac5b1",
        "3008caeb26a909b47761b515d23a1bd3746f6370f7e1e0192c61acea900e7ba2aced1e62230a78dd9d56934f077f2308"),
];

fn hex(s: &str) -> Vec<u8> {
    HEXLOWER.decode(s.as_bytes()).unwrap()
}

fn nist<P: ParameterSet>(cases: &[Case]) {
    for (number, secret, random, message, expected) in cases {
        let (secret, random, message) = (hex(secret), hex(random), hex(message));
        let n = secret.len() / 4;
        let key = SigningKey::<P>::slh_keygen_internal(&secret[..n], &secret[n..2 * n], &secret[2 * n..3 * n]);
        assert_eq!(key.to_vec(), secret, "the key of case {number}");
        let s = key.slh_sign_internal(&[&message], (!random.is_empty()).then_some(&random));
        assert_eq!(HEXLOWER.encode(digest(&SHA384, &s.to_vec()).as_ref()), *expected, "case {number}");
        let public: &VerifyingKey<P> = key.as_ref();
        assert!(public.slh_verify_internal(&[&message], &s).is_ok(), "case {number}");
        let mut broken = s.to_vec();
        broken[number.pow(2) as usize] ^= 1;
        let broken = Signature::<P>::try_from(broken.as_slice()).unwrap();
        assert!(public.slh_verify_internal(&[&message], &broken).is_err(), "case {number}");
    }
}

#[test]
fn slh_dsa_does_what_nist_expects() {
    nist::<Sha2_192s>(SHA2_192S);
    nist::<Sha2_256f>(SHA2_256F);
}

#[test]
fn slh_dsa_gets_along_with_another_implementation() {
    let seed: [u8; 96] = core::array::from_fn(|i| i as u8);
    let ours = SigningKey::<Sha2_256s>::slh_keygen_internal(&seed[..32], &seed[32..64], &seed[64..]);
    let theirs = other::PrivateKey::try_from_bytes(&ours.to_vec().try_into().unwrap()).unwrap();
    let (message, context) = (b"a message", b"a context");
    let a = ours.try_sign_with_context(message, context, None).unwrap().to_vec();
    let b = theirs.try_sign(message, context, false).unwrap();
    assert_eq!(a, b, "without a random part both have to come to the same");
    let public: &VerifyingKey<Sha2_256s> = ours.as_ref();
    let theirs = other::PublicKey::try_from_bytes(&public.to_vec().try_into().unwrap()).unwrap();
    let random = [9; 32];
    let c = ours.try_sign_with_context(message, context, Some(&random)).unwrap().to_vec();
    assert_ne!(a, c);
    assert!(theirs.verify(message, &c.as_slice().try_into().unwrap(), context));
    assert!(!theirs.verify(message, &c.as_slice().try_into().unwrap(), b"another"));
}

#[test]
fn ml_dsa_gets_along_with_another_implementation() {
    let seed: [u8; 32] = core::array::from_fn(|i| i as u8);
    let ours = ml_dsa_87::generate_key_pair(seed);
    let theirs = PqdsaKeyPair::from_seed(&ML_DSA_87_SIGNING, &seed).unwrap();
    assert_eq!(ours.verification_key.as_ref(), theirs.public_key().as_ref());
    let (message, context) = (b"a message", b"a context");
    let s = ml_dsa_87::sign(&ours.signing_key, message, context, [9; 32]).unwrap();
    let public = ParsedPublicKey::new(&ML_DSA_87, ours.verification_key.as_ref()).unwrap();
    let check = PqdsaVerifier::new(&public).unwrap();
    assert!(check.verify_with_context(message, context, s.as_ref()).is_ok());
    assert!(check.verify_with_context(message, b"another", s.as_ref()).is_err());
    let mut s = vec![0; ML_DSA_87_SIGNING.signature_len()];
    theirs.sign_with_context(message, context, &mut s).unwrap();
    let s = ml_dsa_87::MLDSA87Signature::new(s.try_into().unwrap());
    assert!(ml_dsa_87::verify(&ours.verification_key, message, context, &s).is_ok());
    assert!(ml_dsa_87::verify(&ours.verification_key, b"another", context, &s).is_err());
}

#[test]
fn ml_kem_gets_along_with_another_implementation() {
    let ours = mlkem1024::generate_key_pair(core::array::from_fn(|i| i as u8));
    let theirs = EncapsulationKey::new(&ML_KEM_1024, ours.public_key().as_ref()).unwrap();
    let (sent, secret) = theirs.encapsulate().unwrap();
    let sent = mlkem1024::MlKem1024Ciphertext::try_from(sent.as_ref()).unwrap();
    assert_eq!(mlkem1024::decapsulate(ours.private_key(), &sent)[..], *secret.as_ref());
    let theirs = DecapsulationKey::new(&ML_KEM_1024, ours.private_key().as_ref()).unwrap();
    let (sent, secret) = mlkem1024::encapsulate(ours.public_key(), [9; 32]);
    assert_eq!(*theirs.decapsulate(sent.as_ref().into()).unwrap().as_ref(), secret[..]);
}
