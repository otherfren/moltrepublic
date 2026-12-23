// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! The verdicts of the record check on fixed input. Every seat must reach the
//! same ones, so a library that changes one forks a republic. Computed apart
//! from the library.

use ed25519_dalek::{Signature, VerifyingKey};
use molt_daokey::dkg::{check_key_set, Run};

struct Record {
    what: &'static str,
    dao: [&'static str; 2],
    attest: [&'static str; 3],
    holds: bool,
}

const SEATS: [&str; 3] = [
    "d62f016a1efd1e4fdf793eb42cd84471e1ba9f0cf04d1287b5cc71f616287cb8",
    "34b4d9043156cb6dcf0beb0a2949b7559c940d2bcb6dbe8c53a9b30278e3a746",
    "12a41592c8b7c17d4059e7b29b61e8ff96c7415f2f803348f2f017e05b9ea1da",
];

/// Every seat attests every one, so the points alone decide.
const RECORDS: &[Record] = &[
    Record {
        what: "sound",
        dao: ["ef31f15751f8758cd376cb1778bc7274c0add7caf5b93feb070e84df724315c7", "e03f7046d0d25be7dcf4d0b4757bd4555a1303b063906a3b1ffd6c0cd6d1e024"],
        attest: [
            "0ef9cdc1e6faf7f67af053b186c93057d739cd6d3aea95fe8c43d0ff2a0f753e0d5d6540868acaf737de0cb5e57b28b70a0b952f85bee9a51753be2a182b410b",
            "f3bab94f49c5f5f419c214cef58666e815e52c06b04d1ddaa4168821db94db46853cbe6fdb6a5e2de651a4d90acb3e7049857e1e6456fdf30638990a81726805",
            "41cf705ca3049cd9a0833ccb51bcc4b239b6b568e8fcbd6d08ce375894a5722bb082189794a1feca1da24f423708f784afe94b42e7a76a308c1817dc029ee605",
        ],
        holds: true,
    },
    Record {
        what: "a neutral key",
        dao: ["0100000000000000000000000000000000000000000000000000000000000000", "e03f7046d0d25be7dcf4d0b4757bd4555a1303b063906a3b1ffd6c0cd6d1e024"],
        attest: [
            "94a591fcaf474649029b23ca628a50980b4a7fabfef16848b23a7bf3499251ef9f0666ba6821e8fbec62293be17f0351b2a4c96b1127af250365b24fb1d8010d",
            "e8dd2013b5381854039492929d8cf356855325681ba702d0ba28c0415a7c1bdba84994b2f8c79f364d3b068013c7edcc5729e4bff488ce43a87eed1182a21008",
            "50dd61101205930f04d0684a091dc6d13491f1d71ab5b002f12400e05565d17f040c686aad188eceb89da8a6dbc4ff4fc2fc2c5f371370475d89e03432d10009",
        ],
        holds: false,
    },
    Record {
        what: "a key of order 8",
        dao: ["c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a", "e03f7046d0d25be7dcf4d0b4757bd4555a1303b063906a3b1ffd6c0cd6d1e024"],
        attest: [
            "41ac462750ce1f4b2f4703991f19d5a990acd4fff6d58fd1c7a0eb4c427e148c4b6ff901d9bf31e305aa77acc46b3ffd9f12d75964eeacda36fb0baa13db660c",
            "6c849a608df74d42f5475b95fbbf9db66d016785aca05f8a48a28a0e0b496ce6fb688482d55452f5bce9da72f7edb8b94e0d9412421ae70fac5ad0517fd2070d",
            "e9f0a4b7aa35376438fb10bcaa45449f82665b58ace218824996870bc0a466f1e7fa0c46bfd214807e0989572a97eecf1114b30040399f4aaeee02c32190eb06",
        ],
        holds: false,
    },
    Record {
        what: "a key with a torsion part",
        dao: ["56a272195955bc568a0b335a9270e6a0ae1e7b1427f937b3ab6854673ff0cfdb", "e03f7046d0d25be7dcf4d0b4757bd4555a1303b063906a3b1ffd6c0cd6d1e024"],
        attest: [
            "12103436d0478e12a705d66e5eb34f2e3d7a6b8bdeeb79ce201e34d04a9fd420baa91dd4c2c09e11a208a3c31f7d364ca5b0627a0fc77de6d22a983cfebbbe0d",
            "4a920b4204ca335451ec158d0ac6ad219f605aa14c2a85c801ff6f6560b1f781d1eb7c5cf08da2f4cc08bc7a2c542c0e53568aad859bf1e4f53ee8aa374e5d0a",
            "1bb2128f0571987f985631886d65c75164b2976692550871636b33a48568b0f2f14e4c25fa190c938f75346e73dea219210c2738a7690d268ed8c69aaaac2c0b",
        ],
        holds: false,
    },
    Record {
        what: "a key in a second form",
        dao: ["eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f", "e03f7046d0d25be7dcf4d0b4757bd4555a1303b063906a3b1ffd6c0cd6d1e024"],
        attest: [
            "baa8c89e4d13958cd91128898bd306a5dab2568922a69bbaa8ab14d1791cad9c3bcba6048a4fa86c1e77aebcc24bd1e34f695532044faf7404be2ffb9222670f",
            "6a6e670cefbe48b55ec0fb800f631fd182042b5cb2a8c360d2b59d8558558346745d409c15336236b02508549924f10545abf95354b67a233a0edab35b35ba01",
            "aaa65d8b5f89ce126442fd61b9c0382a3ccdde54a7c8b007a3b5b14e23a59d0f2c21086b16fda827c7423c864777904a08a41315b9281f3fb4c57349fb04a702",
        ],
        holds: false,
    },
    Record {
        what: "a key that is no point",
        dao: ["0200000000000000000000000000000000000000000000000000000000000000", "e03f7046d0d25be7dcf4d0b4757bd4555a1303b063906a3b1ffd6c0cd6d1e024"],
        attest: [
            "117b1543da6b704a7adabc42624cfd4ca5c322d264ef251aef003677b48fe70ae0b58ab6f577068d3a29367e02dbe1556f5b586e3d2dbbda22be0f7b4d202e06",
            "881619da89d6883add4ba455a1557d10bc2f073370c1fc2dbc0fb1460448adb551cb7ff8d7089608d69767f818a3ac21bc3b08a9ad30486b78933458d1dad304",
            "d6ef689aafa10dbee0767add9080e7dfb7d89c2e30f4b0c83c246b93e9a5b32b230530bdda555925c81e94b971c519e7c82b2d88092e24abdb7ed57863ecaa06",
        ],
        holds: false,
    },
    Record {
        what: "a neutral second point",
        dao: ["ef31f15751f8758cd376cb1778bc7274c0add7caf5b93feb070e84df724315c7", "0100000000000000000000000000000000000000000000000000000000000000"],
        attest: [
            "a35854f8e5bd7a779118bfc8b12ad1426be7b69bd4ad1cf2627f193eb397f6a2c8b440d67b25d5ac7a8b503f6cfac4b951e8e74baa62100b63afd16457f80809",
            "c4475da87b7aa6167aaa87f0c672fdc9c9691ec9c5cf47891186e83de291d606852e7d427147617fc98db13512378ed8c0d72baf35b05fdc27b8c9b3fcce8a04",
            "8c9d7428a9ce5f3fd22e77a6aa7f03aa8fad6f3cc83fa38994fe4559b087dd73669799d860cef8ef2d8d0cd60bad293eed4d7fe1ec52f5e6713526fb57fcf80e",
        ],
        holds: false,
    },
    Record {
        what: "a second point with a torsion part",
        dao: ["ef31f15751f8758cd376cb1778bc7274c0add7caf5b93feb070e84df724315c7", "b8952cf8e659cd05ee04e7a34b1e9eb5e0c13abcfdecf1fafc49ace8827bce07"],
        attest: [
            "98b7ea4f44997eb6f52cf3b17631b58635d3e260437bfa9eaedf87caac6eaf6536d798d2ed1cfcc431464242bff882c9646f8b287f0ac4e3770627a333450802",
            "0a2394c21aa99fbf7acbb75e6c2c616f1edee3f1c876cf19ee5cf0d4f26c541dbeadd2d2dc20afc66be8a330f882479e3ff28a76267a69fc2ee8ca8102d6a303",
            "e94d6c833fff27c804bb3a6a0c8887ff71f0e3b4d7959e044ffdaa1b3c213db1caf348a989f231432880428ce226260068f4fecb9b8c3b46f0743dcb93c2600c",
        ],
        holds: false,
    },
    Record {
        what: "the public share of seat 1 is neutral",
        dao: ["ef31f15751f8758cd376cb1778bc7274c0add7caf5b93feb070e84df724315c7", "ef31f15751f8758cd376cb1778bc7274c0add7caf5b93feb070e84df72431547"],
        attest: [
            "fe945e8841ce7bc9adba1a95655b325256fc29f90a55a36f6a23029b97bb874fba788266c1a49d5178c72700f826f5adbade768957db4505f62cf36b53310a07",
            "106f488343fd806ac3360c6cf69196c19cf1081535574f99b40b2e0018ff5909627da373cd55b3b5c70de42a1331c61f523c2b3709e97b07c63e49e946a0950e",
            "b6a0421112aacc2fbbc8aa8b95c9038e8bbd2485e90080d38236e4bcf910844613be4bb98b05e865441e6a887088345a240407c1a224d104214925567500d30d",
        ],
        holds: false,
    },
];

fn bytes<const N: usize>(text: &str) -> [u8; N] {
    hex::decode(text).expect("hex").try_into().expect("the length")
}

fn verdict(dao: &[[u8; 32]], attest: &[[u8; 64]]) -> Option<[u8; 32]> {
    let run = Run::new([1; 32], 7, 1, [3; 32], 2, 3, [2; 32]).expect("a run");
    let by_seat = |seat: u16, message: &[u8], sig: &[u8; 64]| {
        let key = VerifyingKey::from_bytes(&bytes(SEATS[usize::from(seat) - 1])).expect("a key");
        key.verify_strict(message, &Signature::from_bytes(sig)).is_ok()
    };
    check_key_set(&run, &[5; 32], dao, attest, &by_seat).ok().map(|g| *g.key())
}

#[test]
fn every_verdict_stays() {
    for r in RECORDS {
        let (dao, attest) = (r.dao.map(bytes), r.attest.map(bytes));
        assert_eq!(verdict(&dao, &attest), r.holds.then_some(dao[0]), "{}", r.what);
        let mut moved = attest;
        moved[2][40] ^= 1;
        assert_eq!(verdict(&dao, &moved), None, "{}", r.what);
    }
}
