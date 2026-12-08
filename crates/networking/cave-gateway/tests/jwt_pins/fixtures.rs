// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Literal tokens and public keys for the tests in `main.rs`.
//!
//! Everything here is test-only. The secret and the key pairs were
//! generated for these tests and are used nowhere else; the private halves
//! of the key pairs were discarded after the tokens were signed. The tokens
//! were produced once, with `jsonwebtoken` 9.3.1, and are never
//! regenerated. Times are fixed: `exp` 4102444800 is 2100-01-01T00:00:00Z
//! and 1000000000 is 2001-09-09T01:46:40Z.
//!
//! Claims of every token unless noted:
//! {"exp":4102444800,"iss":"fixture-key","sub":"fixture-consumer"}

// ── HS256 ────────────────────────────────────────────────────────────────────

// Shared secret of the HS256 tokens.
pub const HS256_SECRET: &str = "cave-gateway-fixture-hs256-secret-test-only";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":4102444800,"iss":"fixture-key","sub":"fixture-consumer"}
pub const HS256: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.uRKz9H4UGEZZNFP1zligwQiPN6SOhrxfkl7awAQAW9I";

// The same claims, signed with a different secret.
pub const HS256_OTHER_SECRET: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.J_gSHljjk2cUjpCsfpbI9OAvv639oeumiWS7Gk-Wi_E";

// The same claims, signed with HS384 and `HS256_SECRET`.
pub const HS384: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzM4NCJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.2cjQrFTJ2vJVuRqUd8mD9zJbLNdwowcbvRo3A5O3I10ktuZ1hWolJzja2ITe8tR0";

// The same claims under the header {"typ":"JWT","alg":"none"}, with an empty
// signature part.
pub const ALG_NONE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJub25lIn0.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.";

// Header and signature of `HS256` around different claims.
// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":4102444800,"iss":"fixture-key","sub":"someone-else"}
pub const HS256_CLAIMS_CHANGED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoic29tZW9uZS1lbHNlIn0.uRKz9H4UGEZZNFP1zligwQiPN6SOhrxfkl7awAQAW9I";

// From here on every HS256 token is signed with `HS256_SECRET`.
// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":1000000000,"iss":"fixture-key","sub":"fixture-consumer"}
pub const HS256_EXPIRED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjEwMDAwMDAwMDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.2MSZvzIiAh39KCv9nw_ohTf2rJbQp3S4Kr1rqMAXN1A";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"iss":"fixture-key","sub":"fixture-consumer"}
pub const HS256_NO_EXP: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJpc3MiOiJmaXh0dXJlLWtleSIsInN1YiI6ImZpeHR1cmUtY29uc3VtZXIifQ.48pE2KenUV-J_tHrh4I9_9Su1-Sz_5-FEuYokRgo1WU";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":"4102444800","iss":"fixture-key","sub":"fixture-consumer"}
pub const HS256_EXP_TEXT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOiI0MTAyNDQ0ODAwIiwiaXNzIjoiZml4dHVyZS1rZXkiLCJzdWIiOiJmaXh0dXJlLWNvbnN1bWVyIn0.pO9UDyWrawC-VGqV4GzkGrAyQBxwvx8Ir6jK6dlHBEE";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":"someone-else","exp":4102444800,"iss":"fixture-key","sub":"fixture-consumer"}
pub const HS256_AUD_TEXT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJzb21lb25lLWVsc2UiLCJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.4rBccgSm_4ymUMXU9ByqZ8-1cislGRPWJ1y0g3gAqtE";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":["someone-else","another"],"exp":4102444800,"iss":"fixture-key","sub":"fixture-consumer"}
pub const HS256_AUD_LIST: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsic29tZW9uZS1lbHNlIiwiYW5vdGhlciJdLCJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.O1HuhyxyB-eSjVcWMJTtoRKGlHA0J5hhkoKSVDsCJpY";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":[],"exp":4102444800,"iss":"fixture-key","sub":"fixture-consumer"}
pub const HS256_AUD_EMPTY_LIST: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOltdLCJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.3S4985KwZIMSG8yTUV0ngY2VZYCpUS-pqo7e_bXp8uQ";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":5,"exp":4102444800,"iss":"fixture-key","sub":"fixture-consumer"}
pub const HS256_AUD_NUMBER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOjUsImV4cCI6NDEwMjQ0NDgwMCwiaXNzIjoiZml4dHVyZS1rZXkiLCJzdWIiOiJmaXh0dXJlLWNvbnN1bWVyIn0.MlTxqi_SBMAmiT7Mb0z1JRRMgLc_v3O6MjZ5OalN7yQ";

// `HS256` without its signature part and the dot before it.
pub const HS256_TWO_PARTS: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9";

// `HS256` with the base64url form of `not json` in place of the header.
pub const HS256_HEADER_NOT_JSON: &str = "bm90IGpzb24.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.uRKz9H4UGEZZNFP1zligwQiPN6SOhrxfkl7awAQAW9I";

// The signature is the one for exactly this text.
// header: {"typ":"JWT","alg":"HS256"}
// claims: not json
pub const HS256_CLAIMS_NOT_JSON: &str =
    "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.bm90IGpzb24.GoYNv0r0yYOqOfTOnWwv_kimUR0VIhXqsFAyZBJfuK4";

// The signature is the one for exactly this text.
// header: {"typ":"JWT","alg":"HS256"}
// claims: "just a string"
pub const HS256_CLAIMS_TEXT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.Imp1c3QgYSBzdHJpbmci.QrAtcVuF0OlMcMEMi49iRauCW8vOp5g4a1QgSNKi98U";

// The signature is the one for exactly this text.
// header: {"typ":"JWT","alg":"HS256"}
// claims: [1,2,3]
pub const HS256_CLAIMS_LIST_OF_THREE: &str =
    "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.WzEsMiwzXQ.FSl_sDU1lFdGFIsmi39nDLqK_WAiYdef7AW4ei158wA";

// The signature is the one for exactly this text.
// header: {"typ":"JWT","alg":"HS256"}
// claims: [4102444800,0,"s","i",5]
pub const HS256_CLAIMS_LIST_OF_FIVE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.WzQxMDI0NDQ4MDAsMCwicyIsImkiLDVd.5gXIqfHlbBe3rTiz4d2pVAjB-3oNURTL_NbaY4dkdpY";

// `HS256` with `!!!` in place of the signature.
pub const HS256_SIGNATURE_NOT_BASE64: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.!!!";

// The same claims under the header {"typ":"JWT","alg":"HS256","ver":1}.
pub const HS256_HEADER_EXTRA_NUMBER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiIsInZlciI6MX0.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.GYlZMlBvZbWHE3sJYrU4bjP45q2GooStBxY25JpyRNA";

// The same claims under the header {"typ":"JWT","alg":"HS256","ver":"1"}.
pub const HS256_HEADER_EXTRA_TEXT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiIsInZlciI6IjEifQ.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.8Ciojs6PkHl4v-HY9VaU01RFkqhtj6_8JJbqplFx134";

// A registered claim that holds a list or an object.
// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":[4102444800],"iss":"fixture-key","sub":"fixture-consumer"}
pub const HS256_EXP_LIST: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOls0MTAyNDQ0ODAwXSwiaXNzIjoiZml4dHVyZS1rZXkiLCJzdWIiOiJmaXh0dXJlLWNvbnN1bWVyIn0.j_fX23L8WRmZgrFkWZUPVlQLZ6WQmJLJR5zmMXxlqIc";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":4102444800,"iss":"fixture-key","nbf":{"v":1},"sub":"fixture-consumer"}
pub const HS256_NBF_OBJECT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5IiwibmJmIjp7InYiOjF9LCJzdWIiOiJmaXh0dXJlLWNvbnN1bWVyIn0.s-r4r8dZWEcKeMWSU4GQg4jvnzX1B4SU_ECENTo4pSc";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":4102444800,"iss":"fixture-key","sub":["a"]}
pub const HS256_SUB_LIST: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjpbImEiXX0.yjAH9dSN_SmKyEzuBOI7Brkex53oCzqCmYJscsJfxSs";

// A registered claim that occurs twice.
// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":4102444800,"iss":"fixture-key","sub":"fixture-consumer","exp":4102444800}
pub const HS256_EXP_TWICE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciIsImV4cCI6NDEwMjQ0NDgwMH0.NZSNkBXUwsDGJLy55rATTw53f6uq30yxLqiSuiMSiH8";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"exp":4102444800,"iss":"fixture-key","sub":"fixture-consumer","iss":"second-key"}
pub const HS256_ISS_TWICE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciIsImlzcyI6InNlY29uZC1rZXkifQ.TNnTPXAtfnGNndXPEe7OqkkiF0dP7-nSQWZ0UZrxls4";

// ── RSA ──────────────────────────────────────────────────────────────────────

// Public half of test key A (2048 bits), as SubjectPublicKeyInfo.
pub const RSA_A_SPKI_PEM: &str = concat!(
    "-----BEGIN PUBLIC KEY-----\n",
    "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAzLmIfN9I/ay8TRZQ89lr\n",
    "nf8BccHXu8YfZ4lxZ4gqLiq1lnbs0iWU44/UcfS8Dl4zyp9pNs9OFK9TYH4uHGYF\n",
    "XP2JzLoObw/RDjlEpb82TP2JrTMXhtWuWYOXyx9fca+foSlDP3Y0Fy+xkK/k52oj\n",
    "0yCLDMghMMUVjYst2d40/Mh0E0Rm+O8X5rxkvnlnKm9PmvujJhBGpEJno62TAh8/\n",
    "qH4moxY5uloquqJNxHZ2JLjhohkzsf3Eu7DGL+02axsVMS4sQrO1M1/294AHXE8s\n",
    "KK6UCzoSa3BMnz6kXqxH4WdA8gmTaCoSjoVFYxtU0zr2URqOaj5iSLdYeVQ+78AJ\n",
    "PQIDAQAB\n",
    "-----END PUBLIC KEY-----\n",
);

// The same key as a PKCS#1 `RSAPublicKey`.
pub const RSA_A_PKCS1_PEM: &str = concat!(
    "-----BEGIN RSA PUBLIC KEY-----\n",
    "MIIBCgKCAQEAzLmIfN9I/ay8TRZQ89lrnf8BccHXu8YfZ4lxZ4gqLiq1lnbs0iWU\n",
    "44/UcfS8Dl4zyp9pNs9OFK9TYH4uHGYFXP2JzLoObw/RDjlEpb82TP2JrTMXhtWu\n",
    "WYOXyx9fca+foSlDP3Y0Fy+xkK/k52oj0yCLDMghMMUVjYst2d40/Mh0E0Rm+O8X\n",
    "5rxkvnlnKm9PmvujJhBGpEJno62TAh8/qH4moxY5uloquqJNxHZ2JLjhohkzsf3E\n",
    "u7DGL+02axsVMS4sQrO1M1/294AHXE8sKK6UCzoSa3BMnz6kXqxH4WdA8gmTaCoS\n",
    "joVFYxtU0zr2URqOaj5iSLdYeVQ+78AJPQIDAQAB\n",
    "-----END RSA PUBLIC KEY-----\n",
);

// Public half of test key B (2048 bits).
pub const RSA_B_SPKI_PEM: &str = concat!(
    "-----BEGIN PUBLIC KEY-----\n",
    "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAqt20hdTbZzmnytFaekBD\n",
    "Xg+/WdvHQGSf0ZQFOp2KOPj0hyeXsU8iIoEVaRIHGNxajA+m81mvGILtE7q1DOAB\n",
    "9qLny8+JOtbG7St41vYRTQbvTTEJzZECvj+ceUvuoEAH/5TJPnbUrPtZLNS3HMxa\n",
    "JawCMZuTe0IJt3We0W+WZZJB+boSbolgV9NuXrvpqbXNs4hxVfMcDWx/n+jp36Ff\n",
    "XcfONGiALR0rAK3+LQv2zZsZ/HEeZ88d0PmNlwYEzAPYKwItoUTa4W+tw4pzHjPX\n",
    "occ4NPZEJRfmwgbnddbraHziMZq4XWZUv+gzrgUck9PPBgcr11XBUkwIHhyL22vo\n",
    "LQIDAQAB\n",
    "-----END PUBLIC KEY-----\n",
);

// Public half of a 1024-bit test key.
pub const RSA_SHORT_SPKI_PEM: &str = concat!(
    "-----BEGIN PUBLIC KEY-----\n",
    "MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQCzqMzv50oH4QUgwnUB8V29/0wQ\n",
    "YHLxTGjiKc2t2RrNXZ83d81zxjqpRWTKdrPLRvxOuSkEOmmoJXnL6JaoX/rQj5Vv\n",
    "GfSbQyWEUjA3lg62cPv+VRFIJAHosQ/J0BrRAbB88MrxtYJFqqgxC3bTVJTUGDqu\n",
    "699XgLCu7Q7GNVmg5wIDAQAB\n",
    "-----END PUBLIC KEY-----\n",
);

// Signed with test key A.
pub const RS256: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.YEETwNs1E7By0QICDC7bssZtHFxbE3weiF0STDYIPfwhCx71m8EP_Ug9ElD8lKoJjQg6LjcNd3-zI6DPNNlS5na5j33K5axVDkCW0FT5udB-jzuvkbFoEi9af5DJk0bt78JJmBr1zShGQsroeSx9V38tgEtG_ig_gT_teNUavY5iWjc3GFYKfBja-ANaH59u4G-duRlMZg3GXGaKCEQPkvDYSHmSIcH5kDKJe-zEyAHW1kQocBsGnLWLOAb-7GnLjHAEN0fvlyTNjkhyF3850NRVuh35XpACM8y3xNqS1JFxyZHLwD-qpNhrD2Nv0ahA_qpbp00BrV5pLRb1S7BY9A";

// Signed with test key A, header {"typ":"JWT","alg":"RS256","kid":"fixture-rsa-a"}.
pub const RS256_KID: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiIsImtpZCI6ImZpeHR1cmUtcnNhLWEifQ.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.WThxFd1r5Jxj2Vh4uG6Yx39qiTz2vzqsPEiViHWLQPC9YLuQ4JDCNQct-HylccqxzBwQBrsmvBug2YtpW1EP3OD8oh8di8TAP64KwrWn1MPkLMeI6UHKhDCKNYIKoBBTa_tMpfvtFUnIVx49XlVo49f104yKqThZyUQObu2DRWk_GxVzuvCN8-Zfu_8CSt2TnheCndNXDFULzjp8OH2xrCPUORKLUQfLPzD43zyoN7wZd5TdRB43OfPUtQl-4BogwGy8UfsMKXUBMP_bC5nWFjNDTR0McnPWLGQyX__yj9e1tyOnHxmvuKwfn4EoknTsdSdY6_YUBJdVv94kADxNsg";

// Signed with test key A, `exp` 1000000000.
pub const RS256_EXPIRED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJleHAiOjEwMDAwMDAwMDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.IDOonHohRjDf9IQKx7n377WBUp3jW7Ng6N9anwQIskN2DCN1LszMSt7etPUmTT3EJw3rJCvZ6foXpeQww3wQ2_03fR1hboYk8LQ3oFa7Peht_wF6q5YUUC2RcvDaIoYX-vaXptED04mjg1kkJ3FLTZKUqbZDdbWNMwrm_NSFQmpFMX8EDRErUOzJDSw49DKNnU4QBbW15Ktfz7U_IFx74ViMKM38M_iRUzOp6yHKqSpjC6SVrnkcep69MrUiv27D38foMDaD0IUg6oydUa5IRnVIETWPGAKDfPKkDe10nlR9SBWtf0i-1dqazyO9Jk6hd8WbIULWOY9qB7bL5o7rWg";

// Signed with test key A, with the additional claim "aud":"someone-else".
pub const RS256_AUD_TEXT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiJzb21lb25lLWVsc2UiLCJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.a46fU9Dkmb6GEqNkVpUlyqQBxLz4n-rxDF8f6mcQgqO2ilrFs_dagZcPBIDxN3aEPp7Pbr5Brjkb2xj0E3ZIoYxVSONsmMtquOJZZd89vn04xwkJgl5XmnTl6kQ6z_Y3Oc_JdemKTbWzixkrFsarKJyDzPJK7cRLHe8Yimy9_QHRkQ3zJJYIixDsiFyb1rC0bnlmW-WEMM251LzNZFcY0c_JG-DKSZ352dg2jt7PU2FZRghwNMaFxLOCKYEMvPp5bK7WVUkIzhAOvUwHPEvWMImRwhcSHghdmCgKanzmsEpy5-AtiP3yEUpEeHT2HrglGsho7zWhFHDYprrP1QGiig";

// Header and signature of `RS256` around the claims of `HS256_CLAIMS_CHANGED`.
pub const RS256_CLAIMS_CHANGED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoic29tZW9uZS1lbHNlIn0.YEETwNs1E7By0QICDC7bssZtHFxbE3weiF0STDYIPfwhCx71m8EP_Ug9ElD8lKoJjQg6LjcNd3-zI6DPNNlS5na5j33K5axVDkCW0FT5udB-jzuvkbFoEi9af5DJk0bt78JJmBr1zShGQsroeSx9V38tgEtG_ig_gT_teNUavY5iWjc3GFYKfBja-ANaH59u4G-duRlMZg3GXGaKCEQPkvDYSHmSIcH5kDKJe-zEyAHW1kQocBsGnLWLOAb-7GnLjHAEN0fvlyTNjkhyF3850NRVuh35XpACM8y3xNqS1JFxyZHLwD-qpNhrD2Nv0ahA_qpbp00BrV5pLRb1S7BY9A";

// Signed with test key A, RS384 and PS256 instead of RS256.
pub const RS384: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzM4NCJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.R--GmK-yaklxyyOw8XBuyvJ7lmVqGacZxdY9FWpco9kaLGs7UdCw7GCxldPdj8khUH005p-PImcVZg-wDEb_mmySqhSGfnoWayUtN2AGOFjcNII1yKhs0hL6YFSwyn_Y8mN26btNVhZYtsmo33mvcBX_TgC7bSR3QqsKLLLA3OXfEaaeUxwqxDFR7aXGziux1z0p5jIehZMgf71MevlQqbNK6puxVHA2Fv1FqS663EfSYTWjqfkX3K4BDFR6tg414o7g9sBnZSGzhq6h7QpVkzb9aEQoO_mDz_9ArDL2V8d54rSqfUQHEUQPiL6fzVNNaYphC8wTQeBNeZIUl5oCyQ";

pub const PS256: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJQUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.eQWp2v5M9jWgrp8Rv5OQvazZ1iH3tDNNU0QCaMX5Fw8pY7F1Qb5HM6voENxxZ_jYsgmLYH_CnWi2A_TVF0a3IR-7pgR8K8V6YMKo_oF6R-F-SFCs1dMuXaIobCDDbIoBlrlQOWY2apMNzq05YDThyqVIjmOar7VNQwrqfROE9KMcg6GToZCbgoajoFu2FdDvVMHj2HNmESeX0vpL5dW6bOTFXdjbMmXdC9GeywSYfTyMBisGIYMhJqvnl9qQ567pPjM8oJDX5WPrTO2WU0dyh9wkYFTUREB4oMuD0o-yDn0jkoAr_O0Tu--GLF3hkHLimisc3cE6RiO_cKcq9wvM0Q";

// RS256 with the 1024-bit test key (signed with the openssl command line).
pub const RS256_SHORT_KEY: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.LPlPSSMfcX16OR0igMjZRo6bZ6nVvOgVPd5F7OFfipqBVjGIstvqpSn63ehNxougU58zV2zQQ9f36Z3Roj9oj6SRE5U8hCNmqbSiyrxWreZNswAaG77Jz6oVTeQH-WaAwo23cB7YTaKiNln7-5ENRmZXAxG4vGU7skGAMopXNts";

// ── EC and EdDSA ─────────────────────────────────────────────────────────────

// Public half of P-256 test key A.
pub const P256_A_SPKI_PEM: &str = concat!(
    "-----BEGIN PUBLIC KEY-----\n",
    "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEpidUqAiFpZYpXjOrCT3v7sOBnryi\n",
    "X8QTIw2sRYVqYcisZmGNlL3UkGSMZjZasynWxD24Hh7zxb+H7MVSt/cPgg==\n",
    "-----END PUBLIC KEY-----\n",
);

// Public half of P-256 test key B.
pub const P256_B_SPKI_PEM: &str = concat!(
    "-----BEGIN PUBLIC KEY-----\n",
    "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEFWRndhGLioS4DwdOHKl57rf9uGLv\n",
    "jvyAy7J8F0eT9NJDvsN18qHk907L+YGuQ3o8Arqv+6ByH6MgtfUaHU16GQ==\n",
    "-----END PUBLIC KEY-----\n",
);

// Public half of P-384 test key A.
pub const P384_A_SPKI_PEM: &str = concat!(
    "-----BEGIN PUBLIC KEY-----\n",
    "MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEV2gK2F/q5eW3iqS14BLaa4rsPFDzbNmQ\n",
    "Tl46h5e2TBzlnweWXerQRbEXxqgEO7frgXVjbB+eCNULB/twLu9ICgUMO4sfdA8v\n",
    "zTvso0OWXnxd2q11l5aiaqZ3EEGW1MHJ\n",
    "-----END PUBLIC KEY-----\n",
);

// Signed with P-256 test key A.
pub const ES256: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.cI0I2XgnrqaojtG3ZMaiVK2HbaarudPukIN_fEqZ9FXjOyr9CDrD8Y4moYPUF4jPeK8ZN15r8O3kgZkqUorvYQ";

// Signed with P-256 test key A, `exp` 1000000000.
pub const ES256_EXPIRED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzI1NiJ9.eyJleHAiOjEwMDAwMDAwMDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.0ScstuHS8Dp_jjXJOdfxC8ZliEYcyGVMTeURxOPDILRIXXf4IoVR9AuUCX5PZxPYE01bnQ1IWuPGqXKcwigg3A";

// Header and signature of `ES256` around the claims of `HS256_CLAIMS_CHANGED`.
pub const ES256_CLAIMS_CHANGED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoic29tZW9uZS1lbHNlIn0.cI0I2XgnrqaojtG3ZMaiVK2HbaarudPukIN_fEqZ9FXjOyr9CDrD8Y4moYPUF4jPeK8ZN15r8O3kgZkqUorvYQ";

// ES384, signed with P-384 test key A.
pub const ES384: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzM4NCJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.3FA_vDBoYiUSKUwqqCIHyptZSuz5z_by7dPxzkprPpfZOHW4LnSjFpqUekJrNHEpNumKcpA8EpxBkNpI_LTgoJQRY6L-xVy6ih6dCOOETCg1oqqrCr_gJguCzDaudL5r";

// EdDSA, signed with an Ed25519 test key.
pub const EDDSA: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJFZERTQSJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlzcyI6ImZpeHR1cmUta2V5Iiwic3ViIjoiZml4dHVyZS1jb25zdW1lciJ9.DnhA_rhdnGndXmzgqG3SpCPotTLyKXmFT7tqIr1AuuAww4XDoJA9cvAEa9QHQiJ4_rdJJ7V_DTHKK3roSEwtBg";
