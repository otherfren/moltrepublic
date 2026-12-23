// SPDX-License-Identifier: GPL-3.0-or-later

//! The verdicts of the signature check on fixed input. Every seat must reach
//! the same ones, so a library that changes one forks a republic.

struct Vector {
    what: &'static str,
    key: &'static str,
    text: &'static [u8],
    sig: &'static str,
    holds: bool,
}

/// RFC 8032 §7.1 tests 1 and 2, then the cases verifiers disagree on.
const VECTORS: &[Vector] = &[
    Vector { what: "rfc 1", key: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a", text: b"", sig: "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b", holds: true },
    Vector { what: "rfc 2", key: "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c", text: b"\x72", sig: "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00", holds: true },
    Vector { what: "sound", key: "0f7608783489684c04726001595638e5258c2ed0bdb3d18d9e3453ea8bb458ad", text: b"molt", sig: "b31b20f50426242514d81b383548bd90de72fd0b8cf2382a88f9f52ce5076b23eb18105ec7ac1638a8f5b3af643e25911785f73b2d405803438f467950bfd009", holds: true },
    Vector { what: "S over the group order", key: "0f7608783489684c04726001595638e5258c2ed0bdb3d18d9e3453ea8bb458ad", text: b"molt", sig: "b31b20f50426242514d81b383548bd90de72fd0b8cf2382a88f9f52ce5076b23d8ec05bbe10f29907e92ab52433804a61785f73b2d405803438f467950bfd019", holds: false },
    Vector { what: "another text", key: "0f7608783489684c04726001595638e5258c2ed0bdb3d18d9e3453ea8bb458ad", text: b"mold", sig: "b31b20f50426242514d81b383548bd90de72fd0b8cf2382a88f9f52ce5076b23eb18105ec7ac1638a8f5b3af643e25911785f73b2d405803438f467950bfd009", holds: false },
    Vector { what: "a neutral key", key: "0100000000000000000000000000000000000000000000000000000000000000", text: b"molt", sig: "b31b20f50426242514d81b383548bd90de72fd0b8cf2382a88f9f52ce5076b23e878dca548664051e5e695d8c157b538a506f9a3dd9f0e9cfed7f4de62238207", holds: false },
    Vector { what: "a neutral key in its second form", key: "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f", text: b"molt", sig: "b31b20f50426242514d81b383548bd90de72fd0b8cf2382a88f9f52ce5076b23e878dca548664051e5e695d8c157b538a506f9a3dd9f0e9cfed7f4de62238207", holds: false },
    Vector { what: "a neutral R", key: "0f7608783489684c04726001595638e5258c2ed0bdb3d18d9e3453ea8bb458ad", text: b"molt", sig: "010000000000000000000000000000000000000000000000000000000000000000dc310a3435b9bee13a23771c29e2a197b49c0f9eae54d81093f65ecf577f04", holds: false },
    Vector { what: "a key with a torsion part, the equation holds", key: "c668425144eca1e8f9a8e178986f150a310e6f426cbc38a42c17a9e0c0e71982", text: b"3", sig: "b31b20f50426242514d81b383548bd90de72fd0b8cf2382a88f9f52ce5076b233e70d617d41c9543a1923363c2a9d53565e7430ce13c40b864afc967f954600f", holds: true },
    Vector { what: "the same, it holds only times the cofactor", key: "c668425144eca1e8f9a8e178986f150a310e6f426cbc38a42c17a9e0c0e71982", text: b"0", sig: "b31b20f50426242514d81b383548bd90de72fd0b8cf2382a88f9f52ce5076b236b8d66102f49229c28d8e0ecc12030810d49a1f21b4c8e49b3c743782fe3c103", holds: false },
    Vector { what: "an R with a torsion part", key: "0f7608783489684c04726001595638e5258c2ed0bdb3d18d9e3453ea8bb458ad", text: b"molt", sig: "186ed2bdbd1a36f6437c5168b0221914018ea4f32a1c3fcd1c1794d64fbd596ee55c74fde1842c0bef7ca6bff39d6b56b9b4e662d0b5a235e17fbc17310a550d", holds: false },
    Vector { what: "no point", key: "0200000000000000000000000000000000000000000000000000000000000000", text: b"molt", sig: "b31b20f50426242514d81b383548bd90de72fd0b8cf2382a88f9f52ce5076b23e878dca548664051e5e695d8c157b538a506f9a3dd9f0e9cfed7f4de62238207", holds: false },
];

#[test]
fn every_verdict_stays() {
    for v in VECTORS {
        assert_eq!(molt_storage::identity_verify(v.key, v.text, v.sig), v.holds, "{}", v.what);
    }
}
