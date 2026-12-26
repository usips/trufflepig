use super::*;

#[test]
fn shipped_migration_steps_are_byte_pinned() {
    use sha2::{Digest, Sha256};
    let pin = |sql: &str| {
        Sha256::digest(sql.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    // V1..V3 pins are the 715ce6c bytes; V4 is the W4-shipped step. Any edit,
    // whitespace included, must fail here and ship as a new step instead.
    let pins = [
        (
            "v1",
            SCHEMA_V1,
            "47413815133d1a963462fbfe86c3efe50886b2efffaa92083e891379b61824a7",
        ),
        (
            "v2",
            SCHEMA_V2,
            "030cc83ff064e0d7f21733a177031cfd20c79e56d800efa30b47bffe8d205345",
        ),
        (
            "v3",
            SCHEMA_V3,
            "89485ffc412986aa7b37a301194160d662386bcbae5fff7149abb5d013d8d982",
        ),
        (
            "v4",
            SCHEMA_V4,
            "3398d71703ed6b759c64530ef903da210e0ddf21c378a1daf4aea3ca89615c15",
        ),
        (
            "v5",
            SCHEMA_V5,
            "a4090c5ffac9c08f2ab5b85397cc97a03613ea1fcadc787dccb027cbad56c40e",
        ),
        (
            "v6",
            SCHEMA_V6,
            "83d284f13f2019c911ad4ded97fcb5ab05469ef89df071d72cc630864a9ec8ce",
        ),
        (
            "v7",
            SCHEMA_V7,
            "650667e03644b553c7712e329fd69433da899aedb20e16445178d7e275f97964",
        ),
        (
            "v8",
            SCHEMA_V8,
            "a182e6dbd24a6ff72524909ab87ee66abf64585afde1616f32cc75e8bd62d13d",
        ),
        (
            "v9",
            SCHEMA_V9,
            "9e78780cdd2f2cb7510f5d048982cf5026e5ca2ba626c9866ecd3631387e94d2",
        ),
        (
            "v10",
            SCHEMA_V10,
            "9deb97568fef879a0d6ad14b33b6fb38092f612d9903eae94c6bd087802530af",
        ),
        (
            "v11",
            SCHEMA_V11,
            "617a1c1e99f3e8307d0bd8e7bbffe7f29c9b5984f8d46be72d1e6b5a0e583624",
        ),
        (
            "v12",
            SCHEMA_V12,
            "8f5948219476f94f1693063521d01e9b94eb2de7948cb39b1ba544d0a2c7dfdb",
        ),
        (
            "v13",
            SCHEMA_V13,
            "1963aac44d5e1f550c3eef6c839467f4760d48468fdcb42b773ffc441dc9f08e",
        ),
        (
            "v14",
            SCHEMA_V14,
            "eb184861a82f4700f51c6842ade9ababb8a5f7d14262b6bab94168328f92fe4e",
        ),
    ];
    for (name, sql, expected) in pins {
        assert_eq!(pin(sql), expected, "migration step {name} bytes changed");
    }
}
