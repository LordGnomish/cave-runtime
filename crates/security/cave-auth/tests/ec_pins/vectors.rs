// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The fixed values the tests are built from, as hexadecimal text.
//!
//! Keys, messages and signatures are the ones of RFC 6979 Appendix A.2.5
//! (P-256), A.2.6 (P-384) and A.2.7 (P-521), copied from the RFC text
//! (https://www.rfc-editor.org/rfc/rfc6979); the keys of the key agreement
//! are the ones of RFC 7518 Appendix C. The values that are in no RFC say
//! how they were computed.

use cave_auth::saml::signing_ecdsa::{EcdsaCurve, HashAlg};

/// One signature of RFC 6979 Appendix A.2.
pub struct Signed {
    pub hash: HashAlg,
    pub message: &'static [u8],
    pub r: &'static str,
    pub s: &'static str,
}

/// A curve, the key pair RFC 6979 gives for it, and a few numbers at the
/// edges of what an encoded key can hold.
pub struct Curve {
    pub curve: EcdsaCurve,
    /// `x` of the RFC: the private key.
    pub private: &'static str,
    /// `Ux` of the RFC: the x-coordinate of the public key.
    pub x: &'static str,
    /// `Uy` of the RFC: the y-coordinate of the public key.
    pub y: &'static str,
    /// `q` of the RFC: the order of the group.
    pub order: &'static str,
    /// The prime of the field (FIPS 186-4 Appendix D.1.2). A coordinate is
    /// a number below it.
    pub prime: &'static str,
    /// The curve has a point with the x-coordinate 0. This is its
    /// y-coordinate: a square root of the coefficient b.
    pub y_at_x_0: &'static str,
    /// The curve has a point with the y-coordinate 1. This is its
    /// x-coordinate: a root of x^3 - 3x + b - 1.
    pub x_at_y_1: &'static str,
    /// The smallest number that is the x-coordinate of no point: here
    /// x^3 - 3x + b has no square root.
    pub x_of_no_point: &'static str,
    /// The object identifier of the curve (RFC 5480 section 2.1.1.1), the
    /// octets after tag and length.
    pub oid: &'static str,
    pub signatures: &'static [Signed],
}

/// P-256, with the key pair of RFC 6979 A.2.5.
pub const P256: Curve = Curve {
    curve: EcdsaCurve::P256,
    private: "c9afa9d845ba75166b5c215767b1d6934e50c3db36e89b127b8a622b120f6721",
    x: "60fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb6",
    y: "7903fe1008b8bc99a41ae9e95628bc64f2f1b20c2d7e9f5177a3c294d4462299",
    order: "ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551",
    prime: "ffffffff00000001000000000000000000000000ffffffffffffffffffffffff",
    y_at_x_0: "66485c780e2f83d72433bd5d84a06bb6541c2af31dae871728bf856a174f93f4",
    x_at_y_1: "6916fac45e568b6b9e2e2ecd611b282e5fcc40a3067d601057f879ce5a8a73cc",
    x_of_no_point: "0000000000000000000000000000000000000000000000000000000000000001",
    oid: "2a8648ce3d030107",
    signatures: &[
        Signed {
            hash: HashAlg::Sha256,
            message: b"sample",
            r: "efd48b2aacb6a8fd1140dd9cd45e81d69d2c877b56aaf991c34d0ea84eaf3716",
            s: "f7cb1c942d657c41d436c7a1b6e29f65f3e900dbb9aff4064dc4ab2f843acda8",
        },
        Signed {
            hash: HashAlg::Sha256,
            message: b"test",
            r: "f1abb023518351cd71d881567b1ea663ed3efcf6c5132b354f28d3b0b7d38367",
            s: "019f4113742a2b14bd25926b49c649155f267e60d3814b4c0cc84250e46f0083",
        },
        Signed {
            hash: HashAlg::Sha384,
            message: b"sample",
            r: "0eafea039b20e9b42309fb1d89e213057cbf973dc0cfc8f129edddc800ef7719",
            s: "4861f0491e6998b9455193e34e7b0d284ddd7149a74b95b9261f13abde940954",
        },
        Signed {
            hash: HashAlg::Sha384,
            message: b"test",
            r: "83910e8b48bb0c74244ebdf7f07a1c5413d61472bd941ef3920e623fbccebeb6",
            s: "8ddbec54cf8cd5874883841d712142a56a8d0f218f5003cb0296b6b509619f2c",
        },
        Signed {
            hash: HashAlg::Sha512,
            message: b"sample",
            r: "8496a60b5e9b47c825488827e0495b0e3fa109ec4568fd3f8d1097678eb97f00",
            s: "2362ab1adbe2b8adf9cb9edab740ea6049c028114f2460f96554f61fae3302fe",
        },
        Signed {
            hash: HashAlg::Sha512,
            message: b"test",
            r: "461d93f31b6540894788fd206c07cfa0cc35f46fa3c91816fff1040ad1581a04",
            s: "39af9f15de0db8d97e72719c74820d304ce5226e32dedae67519e840d1194e55",
        },
    ],
};

/// P-384, with the key pair of RFC 6979 A.2.6.
pub const P384: Curve = Curve {
    curve: EcdsaCurve::P384,
    private: "6b9d3dad2e1b8c1c05b19875b6659f4de23c3b667bf297ba9aa47740787137d8\
              96d5724e4c70a825f872c9ea60d2edf5",
    x: "ec3a4e415b4e19a4568618029f427fa5da9a8bc4ae92e02e06aae5286b300c64\
        def8f0ea9055866064a254515480bc13",
    y: "8015d9b72d7d57244ea8ef9ac0c621896708a59367f9dfb9f54ca84b3f1c9db1\
        288b231c3ae0d4fe7344fd2533264720",
    order: "ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf\
            581a0db248b0a77aecec196accc52973",
    prime: "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffe\
            ffffffff0000000000000000ffffffff",
    y_at_x_0: "c306610fb0ae5a159cf45c06069f22a6c5eb3641c602d42dea2c4b4f75550793\
               406d80d2b91ad54f9048bd487af1ade1",
    x_at_y_1: "2261b2bf605c22f2f3aef6338719b2c486388ad5240719a5257315969ef01ba2\
               7f0a104c89704773a81fdabee6ab5c78",
    x_of_no_point: "0000000000000000000000000000000000000000000000000000000000000000\
                    00000000000000000000000000000001",
    oid: "2b81040022",
    signatures: &[
        Signed {
            hash: HashAlg::Sha256,
            message: b"sample",
            r: "21b13d1e013c7fa1392d03c5f99af8b30c570c6f98d4ea8e354b63a21d3daa33\
                bde1e888e63355d92fa2b3c36d8fb2cd",
            s: "f3aa443fb107745bf4bd77cb3891674632068a10ca67e3d45db2266fa7d1feeb\
                efdc63eccd1ac42ec0cb8668a4fa0ab0",
        },
        Signed {
            hash: HashAlg::Sha256,
            message: b"test",
            r: "6d6defac9ab64dabafe36c6bf510352a4cc27001263638e5b16d9bb51d451559\
                f918eedaf2293be5b475cc8f0188636b",
            s: "2d46f3becbcc523d5f1a1256bf0c9b024d879ba9e838144c8ba6baeb4b53b47d\
                51ab373f9845c0514eefb14024787265",
        },
        Signed {
            hash: HashAlg::Sha384,
            message: b"sample",
            r: "94edbb92a5ecb8aad4736e56c691916b3f88140666ce9fa73d64c4ea95ad133c\
                81a648152e44acf96e36dd1e80fabe46",
            s: "99ef4aeb15f178cea1fe40db2603138f130e740a19624526203b6351d0a3a94f\
                a329c145786e679e7b82c71a38628ac8",
        },
        Signed {
            hash: HashAlg::Sha384,
            message: b"test",
            r: "8203b63d3c853e8d77227fb377bcf7b7b772e97892a80f36ab775d509d7a5feb\
                0542a7f0812998da8f1dd3ca3cf023db",
            s: "ddd0760448d42d8a43af45af836fce4de8be06b485e9b61b827c2f13173923e0\
                6a739f040649a667bf3b828246baa5a5",
        },
        Signed {
            hash: HashAlg::Sha512,
            message: b"sample",
            r: "ed0959d5880ab2d869ae7f6c2915c6d60f96507f9cb3e047c0046861da4a799c\
                fe30f35cc900056d7c99cd7882433709",
            s: "512c8cceee3890a84058ce1e22dbc2198f42323ce8aca9135329f03c068e5112\
                dc7cc3ef3446defceb01a45c2667fdd5",
        },
        Signed {
            hash: HashAlg::Sha512,
            message: b"test",
            r: "a0d5d090c9980faf3c2ce57b7ae951d31977dd11c775d314af55f76c676447d0\
                6fb6495cd21b4b6e340fc236584fb277",
            s: "976984e59b4c77b0e8e4460dca3d9f20e07b9bb1f63beefaf576f6b2e8b22463\
                4a2092cd3792e0159ad9cee37659c736",
        },
    ],
};

/// P-521, with the key pair of RFC 6979 A.2.7.
pub const P521: Curve = Curve {
    curve: EcdsaCurve::P521,
    private: "00fad06daa62ba3b25d2fb40133da757205de67f5bb0018fee8c86e1b68c7e75\
              caa896eb32f1f47c70855836a6d16fcc1466f6d8fbec67db89ec0c08b0e996b8\
              3538",
    x: "01894550d0785932e00eaa23b694f213f8c3121f86dc97a04e5a7167db4e5bcd\
        371123d46e45db6b5d5370a7f20fb633155d38ffa16d2bd761dcac474b9a2f50\
        23a4",
    y: "00493101c962cd4d2fddf782285e64584139c2f91b47f87ff82354d6630f746a\
        28a0db25741b5b34a828008b22acc23f924faafbd4d33f81ea66956dfeaa2bfd\
        fcf5",
    order: "01ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff\
            fffa51868783bf2f966b7fcc0148f709a5d03bb5c9b8899c47aebb6fb71e9138\
            6409",
    prime: "01ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff\
            ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff\
            ffff",
    y_at_x_0: "012df13601594a883ef2d935e44bb90bf4d6619b74e52af7552f97769011c071\
               9eb439cfab2a88d40fe59a2bed1f43557169a2d0a2ccd280c607b92bbf51ffe0\
               b078",
    x_at_y_1: "00d9cb7a32dab342f863edb340f3ea61ddf833e755ce66bb1a918a42714ba05b\
               cdf4ff10994f616a9d80cd0b48b326e3a8a2a8f5634d824875b6e71fb7cddd7b\
               5018",
    x_of_no_point: "0000000000000000000000000000000000000000000000000000000000000000\
                    0000000000000000000000000000000000000000000000000000000000000000\
                    0003",
    oid: "2b81040023",
    signatures: &[
        Signed {
            hash: HashAlg::Sha256,
            message: b"sample",
            r: "01511bb4d675114fe266fc4372b87682baecc01d3cc62cf2303c92b352601265\
                9d16876e25c7c1e57648f23b73564d67f61c6f14d527d54972810421e7d87589\
                e1a7",
            s: "004a171143a83163d6df460aaf61522695f207a58b95c0644d87e52aa1a34791\
                6e4f7a72930b1bc06dbe22ce3f58264afd23704cbb63b29b931f7de6c9d949a7\
                ecfc",
        },
        Signed {
            hash: HashAlg::Sha256,
            message: b"test",
            r: "000e871c4a14f993c6c7369501900c4bc1e9c7b0b4ba44e04868b30b41d80710\
                42eb28c4c250411d0ce08cd197e4188ea4876f279f90b3d8d74a3c76e6f1e465\
                6aa8",
            s: "00cd52dbaa33b063c3a6cd8058a1fb0a46a4754b034fcc644766ca14da8ca5ca\
                9fde00e88c1ad60ccba759025299079d7a427ec3cc5b619bfbc828e7769bcd69\
                4e86",
        },
        Signed {
            hash: HashAlg::Sha384,
            message: b"sample",
            r: "01ea842a0e17d2de4f92c15315c63ddf72685c18195c2bb95e572b9c5136ca4b\
                4b576ad712a52be9730627d16054ba40cc0b8d3ff035b12ae75168397f5d50c6\
                7451",
            s: "01f21a3cee066e1961025fb048bd5fe2b7924d0cd797babe0a83b66f1e35eeaf\
                5fde143fa85dc394a7dee766523393784484bdf3e00114a1c857cde1aa203db6\
                5d61",
        },
        Signed {
            hash: HashAlg::Sha384,
            message: b"test",
            r: "014bee21a18b6d8b3c93fab08d43e739707953244fdbe924fa926d76669e7ac8\
                c89df62ed8975c2d8397a65a49dcc09f6b0ac62272741924d479354d74ff6075\
                578c",
            s: "0133330865c067a0eaf72362a65e2d7bc4e461e8c8995c3b6226a21bd1aa78f0\
                ed94fe536a0dca35534f0cd1510c41525d163fe9d74d134881e35141ed5e8e95\
                b979",
        },
        Signed {
            hash: HashAlg::Sha512,
            message: b"sample",
            r: "00c328fafcbd79dd77850370c46325d987cb525569fb63c5d3bc53950e6d4c5f\
                174e25a1ee9017b5d450606add152b534931d7d4e8455cc91f9b15bf05ec36e3\
                77fa",
            s: "00617cce7cf5064806c467f678d3b4080d6f1cc50af26ca209417308281b68af\
                282623eaa63e5b5c0723d8b8c37ff0777b1a20f8ccb1dccc43997f1ee0e44da4\
                a67a",
        },
        Signed {
            hash: HashAlg::Sha512,
            message: b"test",
            r: "013e99020abf5cee7525d16b69b229652ab6bdf2affcaef38773b4b7d08725f1\
                0cdb93482fdcc54edcee91eca4166b2a7c6265ef0ce2bd7051b7cef945babd47\
                ee6d",
            s: "01fbd0013c674aa79cb39849527916ce301c66ea7ce8b80682786ad60f98f7e7\
                8a19ca69eff5c57400e3b3a0ad66ce0978214d13baf4e9ac60752f7b155e2de4\
                dce3",
        },
    ],
};

/// The three curves.
pub const CURVES: [&Curve; 3] = [&P256, &P384, &P521];

/// What the key of a curve signs when the hash is not the one that belongs
/// to the curve. The nonce is the one of RFC 6979 section 3.2 with the hash
/// that belongs to the curve in the HMAC (SHA-256 for P-256, SHA-384 for
/// P-384, SHA-512 for P-521), not with the hash of the message, so these are
/// not the signatures the RFC prints for the same key, message and hash.
/// They were computed with the algorithm of the RFC written out in Python;
/// that program reproduces the thirty signatures of A.2.5, A.2.6 and A.2.7.
pub const CROSSED: [(&Curve, Signed); 10] = [
    (
        &P256,
        Signed {
            hash: HashAlg::Sha384,
            message: b"sample",
            r: "ca1c84b1d0ad078c0ffe667645edc136034f462cee69a0fdbd8860fe1465d813",
            s: "403ad192be74fff02854c4efcd388d67c710cb2df0391295ecda96acf52e330e",
        },
    ),
    (
        &P256,
        Signed {
            hash: HashAlg::Sha384,
            message: b"test",
            r: "ebde85f1539af67e70dd7a8a6afeeb332aa7f08f01ebb6ab6e04e2a62d2fef75",
            s: "871af45800daddf55619b005a601a7a84f544260f1d2625b2ef5aa7a4f4dd76f",
        },
    ),
    (
        &P256,
        Signed {
            hash: HashAlg::Sha512,
            message: b"sample",
            r: "962705d612647b04822c6060f31270f4b4cd703f6ba8fc1308c2a562ee600fc0",
            s: "af713dc0b1a1423422198a0edbce3b096f25c8e47d80988880ff472e579ab61f",
        },
    ),
    (
        &P256,
        Signed {
            hash: HashAlg::Sha512,
            message: b"test",
            r: "446dbe9032c5c513cf9145f30570734be736904c8bbf974dc2b456b90989e70c",
            s: "fefa3eacef0d264cdb6ae9c682972d956be7cd8d09a3b503d97e36ca4c0f06d2",
        },
    ),
    (
        &P384,
        Signed {
            hash: HashAlg::Sha256,
            message: b"sample",
            r: "e454a531a5674fd24dbf9503f732782c50e93ef0fd188a6fe41af1f30c945133\
                0ff226d61e89cb0b11e62fdc501e76a4",
            s: "6243d35650cba065f0a4001ad0ca4ef03160665e9237815c1bb2a576150446e5\
                622228984b84f41827db839b6be132ad",
        },
    ),
    (
        &P384,
        Signed {
            hash: HashAlg::Sha256,
            message: b"test",
            r: "010c3ab1a300f8c9d63eafa9a41813f0c5416c08814bdfc0236458d6c2603d71\
                c4941f4696e60aff5717476170bb6ab4",
            s: "03c4ad6274c61691346b2178def879424726909af308596ffb6355a042f48a11\
                4e2eb28eaa6918592b4727961057c0c1",
        },
    ),
    (
        &P384,
        Signed {
            hash: HashAlg::Sha512,
            message: b"sample",
            r: "1b583816897af65001e3cb3b39c34b6da1d1a20fda684068ca3dba4449464c79\
                ca23154aaeff058356c82e3a3d42d417",
            s: "a3b9dc03e6df63cc551ebca6e8d63c27d7c411c8854e79947028e306e406a807\
                27dd1e6f29be7ef0dcc1c1301e93fc06",
        },
    ),
    (
        &P384,
        Signed {
            hash: HashAlg::Sha512,
            message: b"test",
            r: "5bffd82390abcf948db248f779783fe566c24a9fd4c1f6db004bd9bce3a6a552\
                243525ed8b02bc2bd595e003a14b4791",
            s: "92f99520c9ad8da8559638c92a6c48cee417f85d7f6a5841b582e73f74400f3f\
                2fadec61d1792c232994af8f5b66a315",
        },
    ),
    (
        &P521,
        Signed {
            hash: HashAlg::Sha384,
            message: b"sample",
            r: "00bc04076e463838a671fe95e25c566541d9caa67baf4521f3326bc712b78234\
                9d0eb1a4c5f50340a1cadaec32fc8879946d925ddc3b6671db51a62f1605d56a\
                34a9",
            s: "01c884a340f1e6b0051911ec3b8335da1ffea3fb3461eb258877c19802190f27\
                61f265534a5b3ba3c22b769897ca3e0cecebcd15083948d0ee1fb2fa26033cb9\
                65c0",
        },
    ),
    (
        &P521,
        Signed {
            hash: HashAlg::Sha384,
            message: b"test",
            r: "0000328cd8ac39e19c8c66758075c3d9d8b82cf47ca5a0f36f3241595dac5d18\
                e0321a72f201826efd048aa819d0675c960fbfa6ad24965d4bab09ab30b3776b\
                8295",
            s: "0139fdbcc8a00e21200024e1828f219a1d32a6dd04093519ae8de11f40bf7ac7\
                35abb1455dcf4c8d1db6aec9d976ecafe602ded2f05cac3c960ebde981fbe725\
                f06c",
        },
    ),
];

/// Two messages whose digest, cut to 256 bits, is a number above the order
/// of P-256: SHA-256 gives ffffffff293886d3... for the first one and SHA-512
/// ffffffff4fbe152f... for the second one. That is so for one digest in
/// 2^32. The messages are the ones of test 325 of `ecdsa_secp256r1_sha256`
/// and test 358 of `ecdsa_secp256r1_sha512` of Project Wycheproof
/// (https://github.com/C2SP/wycheproof).
///
/// RFC 6979 section 3.2 draws the nonce from the digest modulo the order.
/// Each message has the signature with that nonce first, then the one with
/// a nonce drawn from the digest as it is. Both are signatures under the
/// key of A.2.5. They were computed with the program of [`CROSSED`].
pub const DIGEST_ABOVE_THE_ORDER: [[Signed; 2]; 2] = [
    [
        Signed {
            hash: HashAlg::Sha256,
            message: b"3610672442",
            r: "f579af68f595cc5a042b4eabff9e10f4454edd25b7884d0c732208befe3abeb9",
            s: "b057de6d7a8ef5fcda90a45db3f9af274eb18c6e8e61e9990cbf6ed7de9c7162",
        },
        Signed {
            hash: HashAlg::Sha256,
            message: b"3610672442",
            r: "bd3a526b0159b793ef0257001af02f09cbdaf88da6749093ef88918b2b0945ef",
            s: "9698c365d143b55b3ed7f461907cdf431c8e44924f618778684abf73772e25ce",
        },
    ],
    [
        Signed {
            hash: HashAlg::Sha512,
            message: b"13205015725",
            r: "ab475076f78a3aa96e8e2271113a52cbfbaff7d3f7f7b34ad76797511e03419b",
            s: "c22aec949fc4b80caef31c24bae2e2d1bc61461e29c99b5ab9da84d1cae1dfa4",
        },
        Signed {
            hash: HashAlg::Sha512,
            message: b"13205015725",
            r: "4556cc710c2a6cae10b9dd8fa24cdaa73003c96023fc29e7c663b525502e8b9b",
            s: "701b5d8835d64f0da55327d51cd7b9307d3e03471ba59c9ef6a7bbeb4c9973a1",
        },
    ],
];

/// A key pair on P-256 and the coordinates of its public key.
pub struct AgreementKey {
    /// `d`.
    pub private: &'static str,
    pub x: &'static str,
    pub y: &'static str,
}

/// RFC 7518 Appendix C: "Alice's ephemeral key".
pub const ALICE: AgreementKey = AgreementKey {
    private: "d3f3716913d4310a0026de741b3f18893afc8114f0c84682ba677e313a13988a",
    x: "808d060082c176eed3e776a4ac598cc8672c1779f974eecc9b03411ca5b9495d",
    y: "48b5bfc527dfce53d6ac7115237d031ccff87a0570b77350a9e503ee7305a69b",
};

/// RFC 7518 Appendix C: "Bob's key".
pub const BOB: AgreementKey = AgreementKey {
    private: "5449836690d75caf29f0dd029ddb31b3ddb8aba9d2d515c5012465e817d4a9dc",
    x: "c1e349cb61ec70248ce801034c3834e1b88ebe1161cb25af38741f785fcfc4c4",
    y: "7bc96708ef80952b53f8d2555fe72b841ed04588628b1d378a594939500ec9c9",
};

/// The key that is wrapped: the "Key Data" of RFC 3394 section 4.6.
pub const CONTENT_KEY: &str = "00112233445566778899aabbccddeeff000102030405060708090a0b0c0d0e0f";

/// [`CONTENT_KEY`] wrapped for [`BOB`] with an ephemeral key.
///
/// RFC 7518 gives the shared secret Z for Alice and Bob, but derives a key
/// for "A128GCM" from it. The octets here follow from Z with the
/// `AlgorithmID` "A256KW", empty `PartyUInfo` and `PartyVInfo` and
/// `keydatalen` 256 (section 4.6.2): the SHA-256 of 00000001, Z and that
/// `OtherInfo` is the key of the AES Key Wrap (RFC 3394). They were computed
/// in Python with the `cryptography` package.
pub struct Wrapped {
    /// The ephemeral public key.
    pub x: &'static str,
    pub y: &'static str,
    pub wrapped: &'static str,
}

/// With Alice's key. Z is 9e56d91d...fe90c4, as the RFC prints it.
pub const FROM_ALICE: Wrapped = Wrapped {
    x: ALICE.x,
    y: ALICE.y,
    wrapped: "ff3423653129582943b18b6e4a4e413fa762d9e0e02b024878ec10c65929edf2\
              912ea265c6810fe5",
};

/// With the private key 354. The first octet of Z is zero: Z is
/// 00fe1ad3428d4a5ff2dd59b785450e8b956158403a729480d1710cf90562a861.
pub const SHARED_SECRET_WITH_A_ZERO_IN_FRONT: Wrapped = Wrapped {
    x: "5e9e532dac419bb9600e78b4910f919b26acc59ebdf6563c54f17c9a7f5bce3e",
    y: "08706578c21d5fbe0303a97480805f76d5acb9bfef622e4361a9b9912821219e",
    wrapped: "a0eaa44d2c76ac396178ecc12ea423233744d49f8cd7265d120e6dd0a940d3f5\
              c79e39484a7fb36b",
};

/// With the private key 379. The first octet of the x-coordinate is zero.
pub const X_WITH_A_ZERO_IN_FRONT: Wrapped = Wrapped {
    x: "005543894af3d00ed7d740abdbd75c96b06877b787db5f70eea78b90a8d7c00a",
    y: "bb4c85a3d8ea29efaafa24406912dd84d5b14dc32bf656ef6c6bd58a5d943f92",
    wrapped: "3569524c414aab1e5de5ef32aac78d8e4ccd758dd0e7efd6158d051b3343730a\
              38eae65660551791",
};

/// With the private key 43. The first octet of the y-coordinate is zero.
pub const Y_WITH_A_ZERO_IN_FRONT: Wrapped = Wrapped {
    x: "986ae2506f1ff104d04230861d8f4b498f4bc4c6d009b30f7544dc129b82d28d",
    y: "003cccc0a6460e0ae328a4d97d3c7b61d86fc6289c189f2525110c441bb07e97",
    wrapped: "df1c0fdb08c5d2ed91875772ff4a209d02ca3c06c46997a1a431e238a353136a\
              4e03dcd9ca80b673",
};
