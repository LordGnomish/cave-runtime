// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Literal tokens and public key material for the tests in `main.rs`.
//!
//! Everything here is test-only. The secrets and key pairs were generated
//! for these tests and are used nowhere else; the private halves of the key
//! pairs were discarded after the tokens were signed. The tokens were
//! produced once, with `jsonwebtoken` 9.3.1, and are never regenerated.
//! Times are fixed: `exp` 4102444800 is 2100-01-01T00:00:00Z and
//! 1000000000 is 2001-09-09T01:46:40Z.

// ── `AuthEngine::validate_jwt`: HS256 with a shared secret ─────────────────────

// Shared secret of the engine under test.
pub const HS256_SECRET: &str = "cave-mesh-fixture-hs256-secret-test-only";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":4102444800,"groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const VALID: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ._Hb8O-VfpiMWXQYAPcDCslch1AJLxkgwFXDyiqpKqQI";

// The claims of `VALID`, signed with a different secret.
// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":4102444800,"groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const OTHER_SECRET: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ.jYuJU4i5Q2SlkWrdAPpUIpYitUiuXKWFnBZSHkWa_94";

// header: {"typ":"JWT","alg":"HS384"}
// claims: {"exp":4102444800,"groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const HS384: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzM4NCJ9.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ._C-UEU2DkA8RkvEHKBwQSrDVF4DgrLXRFeFC3bnhDrgAbS_3HDnHT8tEcOLSEH9R";

// header: {"typ":"JWT","alg":"HS512"}
// claims: {"exp":4102444800,"groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const HS512: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzUxMiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ.d1m6iQsI-JlnmN5K-i973rHJCvS_5choGNUKVH0K2lMTb2lbbHfJJ2lmBMFT57uzDMi17hgE6Jkq6aCqCZlywA";

// No signature algorithm in the header and an empty signature part.
// header: {"typ":"JWT","alg":"none"}
// claims: {"exp":4102444800,"groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const ALG_NONE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJub25lIn0.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ.";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":1000000000,"groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const EXPIRED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjEwMDAwMDAwMDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ.0SxEW_bxOqkP7Niz3-kw_QyuObY7SDAFE6fPMW8OhLQ";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const NO_EXP: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJncm91cHMiOlsiZGV2Il0sImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUub3JnIiwic3ViIjoic3BpZmZlOi8vZXhhbXBsZS5vcmcvbnMvZGVmYXVsdC9zYS9maXh0dXJlIn0.zQzVE1N7SOp5f3DNKrOyJEQecnsnQgk7HRXjsKZOSUY";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":"4102444800","groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const EXP_TEXT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOiI0MTAyNDQ0ODAwIiwiZ3JvdXBzIjpbImRldiJdLCJpc3MiOiJodHRwczovL2lzc3Vlci5leGFtcGxlLm9yZyIsInN1YiI6InNwaWZmZTovL2V4YW1wbGUub3JnL25zL2RlZmF1bHQvc2EvZml4dHVyZSJ9.ZxHD7w8d3SHdENICK_HjIK8nyIWmECa7X7F-RmspaKU";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":null,"groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const EXP_NULL: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOm51bGwsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ.681pkeYaipFckLs1fKiPspzyIjriVqbp46zpIW3TCL4";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":-1,"groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const EXP_NEGATIVE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOi0xLCJncm91cHMiOlsiZGV2Il0sImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUub3JnIiwic3ViIjoic3BpZmZlOi8vZXhhbXBsZS5vcmcvbnMvZGVmYXVsdC9zYS9maXh0dXJlIn0.T5Wg7Swv5zrzAamtDKSIXN0WjSzHKNr4yYkW_Prssk8";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":4102444800.5,"groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const EXP_FRACTION: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAuNSwiZ3JvdXBzIjpbImRldiJdLCJpc3MiOiJodHRwczovL2lzc3Vlci5leGFtcGxlLm9yZyIsInN1YiI6InNwaWZmZTovL2V4YW1wbGUub3JnL25zL2RlZmF1bHQvc2EvZml4dHVyZSJ9.fudnjP1-nlMbGbbvW3BBTRO_eJ76v53CCuIiRhsNvu4";

// `nbf` 4102358400 is 2099-12-31T00:00:00Z.
// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":4102444800,"groups":["dev"],"iss":"https://issuer.example.org","nbf":4102358400,"sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const NBF_FUTURE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJuYmYiOjQxMDIzNTg0MDAsInN1YiI6InNwaWZmZTovL2V4YW1wbGUub3JnL25zL2RlZmF1bHQvc2EvZml4dHVyZSJ9.tptfpjxF8CmDWcYTMInh3725ezbJp00C3cg1Vjyjbk8";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":4102444800,"groups":["dev"],"iss":"https://issuer.example.org"}
pub const NO_SUB: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmcifQ.AQP9Y7rX_32bw0Kk_SNFUjyJV5WIuOwIjbOnnepWzZ4";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":4102444800,"groups":["dev"],"iss":"https://issuer.example.org","sub":5}
pub const SUB_NUMBER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOjV9.KIjOm8THYLbIOQkRZlCYbOzNTFnh1mx6n8cVqTxHBSo";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":"someone-else","exp":4102444800,"groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const AUD_TEXT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJzb21lb25lLWVsc2UiLCJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ.QbJ2NybSyKDL9YDoyE4HymKwL88TrpaiTP0te9yhlEs";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":["someone-else","another"],"exp":4102444800,"groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const AUD_LIST: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsic29tZW9uZS1lbHNlIiwiYW5vdGhlciJdLCJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ.HoMekJoptgouqbuHPiV2yXfS7dmIivkd-byig-Cqe9Y";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":[],"exp":4102444800,"groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const AUD_EMPTY_LIST: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOltdLCJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ.BT8po76Nj9XabbaRt_zQ3nx-_8LQFTfVHwmvW66i1xg";

// Header and signature of `VALID` around different claims.
// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":4102444800,"groups":["dev"],"iss":"https://issuer.example.org","sub":"someone-else"}
pub const CLAIMS_CHANGED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzb21lb25lLWVsc2UifQ._Hb8O-VfpiMWXQYAPcDCslch1AJLxkgwFXDyiqpKqQI";

// `VALID` without its signature part and the dot before it.
pub const TWO_PARTS: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ";

// `VALID` followed by a fourth part.
pub const FOUR_PARTS: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ._Hb8O-VfpiMWXQYAPcDCslch1AJLxkgwFXDyiqpKqQI.extra";

// `VALID` with `!!!` in place of the header.
pub const HEADER_NOT_BASE64: &str = "!!!.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ._Hb8O-VfpiMWXQYAPcDCslch1AJLxkgwFXDyiqpKqQI";

// `VALID` with the base64url form of `not json` in place of the header.
pub const HEADER_NOT_JSON: &str = "bm90IGpzb24.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ._Hb8O-VfpiMWXQYAPcDCslch1AJLxkgwFXDyiqpKqQI";

// Claims part `!!!`; the signature is the one for exactly this text.
pub const CLAIMS_NOT_BASE64: &str =
    "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.!!!.m3QuypRmeXrT6vXEs6bFl-8-LrS-5_dGM4pM_TQrPls";

// The signature is the one for exactly this text.
// header: {"typ":"JWT","alg":"HS256"}
// claims: not json
pub const CLAIMS_NOT_JSON: &str =
    "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.bm90IGpzb24._9n56gUNnS7T7OqI3ZqxrAJzYFUml6Qz-peKUZi9PQM";

// The signature is the one for exactly this text.
// header: {"typ":"JWT","alg":"HS256"}
// claims: [1,2,3]
pub const CLAIMS_LIST: &str =
    "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.WzEsMiwzXQ.d3Edv7Bzx3whShmA9mgr_ARrSOOXyhuhbKX_O5Xx4_Q";

// `VALID` with nothing after the second dot.
pub const SIGNATURE_EMPTY: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ.";

// `VALID` with `!!!` in place of the signature.
pub const SIGNATURE_NOT_BASE64: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ.!!!";

// `VALID` without the last two characters of its signature.
pub const SIGNATURE_SHORTENED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ._Hb8O-VfpiMWXQYAPcDCslch1AJLxkgwFXDyiqpKq";

// `VALID` followed by a line feed.
pub const TRAILING_NEWLINE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ._Hb8O-VfpiMWXQYAPcDCslch1AJLxkgwFXDyiqpKqQI\n";

// A header parameter outside RFC 7515 whose value is a number.
// header: {"typ":"JWT","alg":"HS256","ver":1}
// claims: {"exp":4102444800,"groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const HEADER_EXTRA_NUMBER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiIsInZlciI6MX0.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ.tshpxR_DqatxTyUrgl9044orsfgOq8qco9YClEBEy40";

// A header parameter outside RFC 7515 whose value is text.
// header: {"typ":"JWT","alg":"HS256","ver":"1"}
// claims: {"exp":4102444800,"groups":["dev"],"iss":"https://issuer.example.org","sub":"spiffe://example.org/ns/default/sa/fixture"}
pub const HEADER_EXTRA_TEXT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiIsInZlciI6IjEifQ.eyJleHAiOjQxMDI0NDQ4MDAsImdyb3VwcyI6WyJkZXYiXSwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5vcmciLCJzdWIiOiJzcGlmZmU6Ly9leGFtcGxlLm9yZy9ucy9kZWZhdWx0L3NhL2ZpeHR1cmUifQ.YnYHB5kdGv-ztm_0MLq07w0mzTvkogWcJyLgMYIKNdY";

// ── `jwks`: keys built from JWK members ─────────────────────────────────────────
//
// Claims of every token below unless noted:
// {"aud":"mesh-fixture-audience","exp":4102444800,"iss":"https://issuer.example.org","sub":"fixture-workload"}

// `k` of the symmetric test key, in the standard base64 alphabet.
pub const OCT_K: &str = "Y2F2ZS1tZXNoLWp3a3MtZml4dHVyZS1obWFjLXNlY3JldC10ZXN0LW9ubHk=";

// Modulus of test key A (2048 bits); the exponent of every RSA test key is `AQAB`.
pub const RSA_A_N: &str = "zLmIfN9I_ay8TRZQ89lrnf8BccHXu8YfZ4lxZ4gqLiq1lnbs0iWU44_UcfS8Dl4zyp9pNs9OFK9TYH4uHGYFXP2JzLoObw_RDjlEpb82TP2JrTMXhtWuWYOXyx9fca-foSlDP3Y0Fy-xkK_k52oj0yCLDMghMMUVjYst2d40_Mh0E0Rm-O8X5rxkvnlnKm9PmvujJhBGpEJno62TAh8_qH4moxY5uloquqJNxHZ2JLjhohkzsf3Eu7DGL-02axsVMS4sQrO1M1_294AHXE8sKK6UCzoSa3BMnz6kXqxH4WdA8gmTaCoSjoVFYxtU0zr2URqOaj5iSLdYeVQ-78AJPQ";

// Modulus of test key B (2048 bits).
pub const RSA_B_N: &str = "qt20hdTbZzmnytFaekBDXg-_WdvHQGSf0ZQFOp2KOPj0hyeXsU8iIoEVaRIHGNxajA-m81mvGILtE7q1DOAB9qLny8-JOtbG7St41vYRTQbvTTEJzZECvj-ceUvuoEAH_5TJPnbUrPtZLNS3HMxaJawCMZuTe0IJt3We0W-WZZJB-boSbolgV9NuXrvpqbXNs4hxVfMcDWx_n-jp36FfXcfONGiALR0rAK3-LQv2zZsZ_HEeZ88d0PmNlwYEzAPYKwItoUTa4W-tw4pzHjPXocc4NPZEJRfmwgbnddbraHziMZq4XWZUv-gzrgUck9PPBgcr11XBUkwIHhyL22voLQ";

// Modulus of a 1024-bit test key.
pub const RSA_SHORT_N: &str = "s6jM7-dKB-EFIMJ1AfFdvf9MEGBy8Uxo4inNrdkazV2fN3fNc8Y6qUVkynazy0b8TrkpBDppqCV5y-iWqF_60I-Vbxn0m0MlhFIwN5YOtnD7_lURSCQB6LEPydAa0QGwfPDK8bWCRaqoMQt201SU1Bg6ruvfV4Cwru0OxjVZoOc";

// P-256 test key A.
pub const P256_A_X: &str = "pidUqAiFpZYpXjOrCT3v7sOBnryiX8QTIw2sRYVqYcg";

pub const P256_A_Y: &str = "rGZhjZS91JBkjGY2WrMp1sQ9uB4e88W_h-zFUrf3D4I";

// P-256 test key B.
pub const P256_B_X: &str = "FWRndhGLioS4DwdOHKl57rf9uGLvjvyAy7J8F0eT9NI";

pub const P256_B_Y: &str = "Q77DdfKh5PdOy_mBrkN6PAK6r_ugch-jILX1Gh1Nehk";

// P-384 test key A.
pub const P384_A_X: &str = "V2gK2F_q5eW3iqS14BLaa4rsPFDzbNmQTl46h5e2TBzlnweWXerQRbEXxqgEO7fr";

pub const P384_A_Y: &str = "gXVjbB-eCNULB_twLu9ICgUMO4sfdA8vzTvso0OWXnxd2q11l5aiaqZ3EEGW1MHJ";

// One token per algorithm, signed with the symmetric key, RSA key A,
// P-256 key A (ES256) and P-384 key A (ES384).
pub const JWKS_HS256: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJtZXNoLWZpeHR1cmUtYXVkaWVuY2UiLCJleHAiOjQxMDI0NDQ4MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUub3JnIiwic3ViIjoiZml4dHVyZS13b3JrbG9hZCJ9.gOQjDbpGRbHUxOXROWxQweQHboWsa_kwq9zxIVXlHDA";

pub const JWKS_HS384: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzM4NCJ9.eyJhdWQiOiJtZXNoLWZpeHR1cmUtYXVkaWVuY2UiLCJleHAiOjQxMDI0NDQ4MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUub3JnIiwic3ViIjoiZml4dHVyZS13b3JrbG9hZCJ9.Qu8rfThYKAFH4vjgV_ZmctXWT-J1x1aaoyBqxZySfOruGEaGYQc1c_QL2rTmUwOq";

pub const JWKS_HS512: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzUxMiJ9.eyJhdWQiOiJtZXNoLWZpeHR1cmUtYXVkaWVuY2UiLCJleHAiOjQxMDI0NDQ4MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUub3JnIiwic3ViIjoiZml4dHVyZS13b3JrbG9hZCJ9.8rVrXMSuBNrn4_TJxs_nBtpWZYthGLwy74TpmPRtHTf2LZm8U_CTxT2Cz_NetrWaiRX9V9N8OW1PyYhuz05qtA";

pub const JWKS_RS256: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiJtZXNoLWZpeHR1cmUtYXVkaWVuY2UiLCJleHAiOjQxMDI0NDQ4MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUub3JnIiwic3ViIjoiZml4dHVyZS13b3JrbG9hZCJ9.ehiOOxFksCY2E1FrojkthCJQylAaulmQMi747At0I3fc5z3HEteZWJlIdZnAKVtuL_zxrC6zaNy0BUDgr1uaNtIlp4B29zQRxbX30UtwQtHqYbb12X7XK6ych2UKZEky5oqjyAJxipKh_9WMeNeIZ42sB5fLJ9hfCj1515fzGSShgKb8QiC1Mur_PhQeAq9NDfOMEMu6VoKsOIQiwb2hDO1YQim6WFLVm-PeCwFjixX_tXJ4JBwIq52tqMF5mXdMcR6Gqdoh2DJBEguLi2PqDUKRqM_R2VGYfcDyLyjTLkiV8b3nD8JvIJPR_Wcgtl4XQAdCzi_IU4W5iaSDiyHLcA";

pub const JWKS_RS384: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzM4NCJ9.eyJhdWQiOiJtZXNoLWZpeHR1cmUtYXVkaWVuY2UiLCJleHAiOjQxMDI0NDQ4MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUub3JnIiwic3ViIjoiZml4dHVyZS13b3JrbG9hZCJ9.BRlkP8XrC6F8n8eBfF6bVdoUMgzVgrMgV_73UUWfKAiZwea5mWlSVGZY-5XDMl3wiKbnvwkbo7c81zANkGLU8SRkYu8LPgmXlvr7zxXDCBFi9rEdDeN9aS-EU_dqCaCA3QT_TISu5eKIGM2itbhK5aaeYEplz8h8iF9NPCyXyc3HVFLAMK9gEPHlJFjN3POLCHsQpZP-oieGsqvcEmUovFvUkgUo1rFbgLpyHqlLvIkL3l0cxzuXUCotKHe1USXTgr77zlppWBwok3xm96ZvhgfA-cn6R44BuJ7FaNaBz87r5Zrc2DP3PSLyUyIoTnmsCT6aKd1GAK3rJJElG_tZLg";

pub const JWKS_RS512: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzUxMiJ9.eyJhdWQiOiJtZXNoLWZpeHR1cmUtYXVkaWVuY2UiLCJleHAiOjQxMDI0NDQ4MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUub3JnIiwic3ViIjoiZml4dHVyZS13b3JrbG9hZCJ9.bUKlrl8VvNmmOlivLmSVKrLk-zFxAOGZFaWQkZPLsA4SoPpuf71YxMwxDtQWHaLURVqJ_TOb7lbyf_3u2TYs69tKJEuhtaulVgv2TY0DPd7B4T1M-sTdPfYjMATeY0XImkoR96asGP-_6nM3onnLoLikjixuGcAsv78dJJdXi2d2mHLxuV-_tHedPJoY0LSL8EUH33zSxox7lYinRUAR_BGKALe0R9IDlR1KfJousIdRMqcBtrkyZb5fOHkiJd3LJLBtR-BnheqpThOoculNQG-To8NkvhD8T1U46LPm5MavyBuS6yUTkv3qbY9lEqezFYOThpHYBFPOSl2TPgajgQ";

pub const JWKS_ES256: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzI1NiJ9.eyJhdWQiOiJtZXNoLWZpeHR1cmUtYXVkaWVuY2UiLCJleHAiOjQxMDI0NDQ4MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUub3JnIiwic3ViIjoiZml4dHVyZS13b3JrbG9hZCJ9.460j-6_GMuJ379zw6K9Wl1ck7apv-uu04J8ve2Og9qJCtlQA1pUEpk2_Ocs-oHfXgGkMppFmA7_9YRW-9zFdXA";

pub const JWKS_ES384: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzM4NCJ9.eyJhdWQiOiJtZXNoLWZpeHR1cmUtYXVkaWVuY2UiLCJleHAiOjQxMDI0NDQ4MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUub3JnIiwic3ViIjoiZml4dHVyZS13b3JrbG9hZCJ9.WrJve2R9caOgN6NTMh6srfcGPDAdGo539S9bYdiIsK1KStdWCdT9cUvr83wrw-zKlRxgbCYoROhqEY1csm3WxVkerPWZz9xyW73bIIBd9ARkrYvrzc4qDdDvUHZZL7xa";

// RS256, RSA key A.
// header: {"typ":"JWT","alg":"RS256"}
// claims: {"aud":"mesh-fixture-audience","exp":1000000000,"iss":"https://issuer.example.org","sub":"fixture-workload"}
pub const JWKS_RS256_EXPIRED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiJtZXNoLWZpeHR1cmUtYXVkaWVuY2UiLCJleHAiOjEwMDAwMDAwMDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUub3JnIiwic3ViIjoiZml4dHVyZS13b3JrbG9hZCJ9.gzYHPu0tQ-CVLbsgGi9zXd5xKSciO3klIa5IdLif8f24KNETLW2mbeKGOUxcAuQ4bTIoSsqq4vnsNXxkAWEWV4vl6sN-InFI2Mch78lknGy4qjXPe6TseuU2lXo96oAL3lQr9IX33Th_CtgiFDTTHrtx-JTW_zIl60lIzyrgvGuXeY4ox_PTExGTfEf7fj2kqA5LD3-o2GqAUVD-dcgpIWUtLXkeOWeu4yiVUuOk1Tg8tfhn3LblT0zOLFtY_Vklvgd5RCg7YbazRyANgTXuWi2Bfk6y97daZ3cyykaAi7ICOopZVbMOrgQJ5_AyeyLBgW_yVQJ0QuKyzrFznSkYew";

// RS256, RSA key A.
// header: {"typ":"JWT","alg":"RS256"}
// claims: {"aud":"mesh-fixture-audience","exp":4102444800,"iss":"https://other-issuer.example.net","sub":"fixture-workload"}
pub const JWKS_RS256_OTHER_ISSUER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiJtZXNoLWZpeHR1cmUtYXVkaWVuY2UiLCJleHAiOjQxMDI0NDQ4MDAsImlzcyI6Imh0dHBzOi8vb3RoZXItaXNzdWVyLmV4YW1wbGUubmV0Iiwic3ViIjoiZml4dHVyZS13b3JrbG9hZCJ9.arueJ28q8lqRcU4XODVnd5FESrTrnNRyOQRQCD8d2rOi5YtArTzJdMQgSTdOboGYaZIn02pgeQsbNHWk6QO7JvAEyP7DaKRhU38uVUdYIfPK_mos_1hixdzGXH94dqo8lBMi3SL_0c1Aof2M_Ckh4_Bsb41xnYPiia9IOz_4p3qzYPeKg0Q-uLCM8lL9TFkB2YtDXDqp98drlEz8xc8y0WFTS2qR40pXicyE2fPsrx919cHVtWNyfby5fMedBxqFQ3adNANWCxKz8ut8qKiiSDreBj-w9RJXGup_bFlq0c7Pz8HdbZ-gZwuPKT2VtGxoWOj-T9BxkmGcuA-sYaj6vQ";

// RS256, RSA key A.
// header: {"typ":"JWT","alg":"RS256"}
// claims: {"aud":"someone-else","exp":4102444800,"iss":"https://issuer.example.org","sub":"fixture-workload"}
pub const JWKS_RS256_OTHER_AUDIENCE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiJzb21lb25lLWVsc2UiLCJleHAiOjQxMDI0NDQ4MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUub3JnIiwic3ViIjoiZml4dHVyZS13b3JrbG9hZCJ9.ftzrU4scPFWRRWDKKjttFBZnsoR9DmMLnDz4GK4ZmRvo6UctkMzlnutJ3O7-z72A5EaQAjeXMT_BO2U1iIPkiDnh7QaT8wbYRKShwuXp_7iikHdCgC3pRh5NZgLnzLbEjdZcbHp1JfsL7INNYhTVGvNHII7JGtlB-W5WgAT-1KhM6T4EubwAEyqVqTl7BohAC54kNWb6xgk0sOw54QJZajSfZOR_PUPYk_Co7SF5h86fo0ZbnzxTevwtWihy2ysDndI87j7S8yj939A1lHrMOLad4EWzxXSJAdLtaVH0qAjfE9cQiCfur7EdcRy20MB3-T26G5PTk8FrxwXbzFTnaA";

// RS256 with the 1024-bit test key (signed with the openssl command line).
pub const JWKS_RS256_SHORT_KEY: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiJtZXNoLWZpeHR1cmUtYXVkaWVuY2UiLCJleHAiOjQxMDI0NDQ4MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUub3JnIiwic3ViIjoiZml4dHVyZS13b3JrbG9hZCJ9.ayKb12aWgh226_yKXKMRjtpjNVagPlPlP-zTCeqezf7yLxUV3z6repcpMt1NVYlHuDyauLLMA3_ZP6hJl6OAuy3ckp5ZEEGOhUoKPLWmcuUqYE8LjhlzbuI5fcnlkfraos4LnscCDZiXe0K6VEvEyzITJWA4wDZ0MLlfn0Zmo3g";
