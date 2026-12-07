// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Literal service account tokens for the tests in `main.rs`.
//!
//! Everything here is test-only. The secret was generated for these tests
//! and is used nowhere else. The tokens were produced once, with
//! `jsonwebtoken` 9.3.1, and are never regenerated. Times are fixed: `exp`
//! 4102444800 is 2100-01-01T00:00:00Z, `nbf`/`iat` 1767225600 is
//! 2026-01-01T00:00:00Z and 1000000000 is 2001-09-09T01:46:40Z.

// Signing secret of the issuer under test.
pub const SECRET: &[u8] = b"cave-apiserver-fixture-hs256-secret-test-only";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":["https://api.example.com"],"exp":4102444800,"iat":1767225600,"iss":"https://issuer.example.com","jti":"6a1f0c3e-2b4d-4e5f-8a7b-9c0d1e2f3a4b","kubernetes.io":{"namespace":"default","serviceaccount":{"name":"fixture-sa","uid":"uid-default-fixture-sa"},"tenant_id":"acme"},"nbf":1767225600,"sub":"system:serviceaccount:default:fixture-sa"}
pub const VALID: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoxNzY3MjI1NjAwLCJzdWIiOiJzeXN0ZW06c2VydmljZWFjY291bnQ6ZGVmYXVsdDpmaXh0dXJlLXNhIn0.Op2UdR2qgodOcUfy_5tWYDhjGJJ_31M3b0P6FC5xTvo";

// The claims of `VALID`, signed with a different secret.
pub const OTHER_SECRET: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoxNzY3MjI1NjAwLCJzdWIiOiJzeXN0ZW06c2VydmljZWFjY291bnQ6ZGVmYXVsdDpmaXh0dXJlLXNhIn0.MUfUdb9_Xy8I7-Sjol7IoQ-XA83BmYZi9KrQDdVCXTE";

// The claims of `VALID`, signed with HS384 and with HS512 instead of HS256.
pub const HS384: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzM4NCJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoxNzY3MjI1NjAwLCJzdWIiOiJzeXN0ZW06c2VydmljZWFjY291bnQ6ZGVmYXVsdDpmaXh0dXJlLXNhIn0.iWhFRnH6SbdJC4nXcNKXA2EueKbPaLVBTxqERWzDwHGgyIErGqPXLSv1jYR6mvoW";

pub const HS512: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzUxMiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoxNzY3MjI1NjAwLCJzdWIiOiJzeXN0ZW06c2VydmljZWFjY291bnQ6ZGVmYXVsdDpmaXh0dXJlLXNhIn0.48--pi40KAlZsfkOKEinggOe4CxhAvY1egW3Khw0IkvdMzNQ4Tl4jbB-VP7U-UJu4C63nNJuNE0KeZ1o4G3xWQ";

// The claims of `VALID` under the header {"typ":"JWT","alg":"none"}, with an empty
// signature part.
pub const ALG_NONE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJub25lIn0.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoxNzY3MjI1NjAwLCJzdWIiOiJzeXN0ZW06c2VydmljZWFjY291bnQ6ZGVmYXVsdDpmaXh0dXJlLXNhIn0.";

// Header and signature of `VALID` around different claims.
// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":["https://api.example.com"],"exp":4102444800,"iat":1767225600,"iss":"https://issuer.example.com","jti":"6a1f0c3e-2b4d-4e5f-8a7b-9c0d1e2f3a4b","kubernetes.io":{"namespace":"default","serviceaccount":{"name":"fixture-sa","uid":"uid-default-fixture-sa"},"tenant_id":"acme"},"nbf":1767225600,"sub":"someone-else"}
pub const CLAIMS_CHANGED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoxNzY3MjI1NjAwLCJzdWIiOiJzb21lb25lLWVsc2UifQ.Op2UdR2qgodOcUfy_5tWYDhjGJJ_31M3b0P6FC5xTvo";

// From here on every token is signed with `SECRET` and differs from `VALID` in the
// claims shown.
// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":["https://api.example.com"],"exp":1000000000,"iat":1767225600,"iss":"https://issuer.example.com","jti":"6a1f0c3e-2b4d-4e5f-8a7b-9c0d1e2f3a4b","kubernetes.io":{"namespace":"default","serviceaccount":{"name":"fixture-sa","uid":"uid-default-fixture-sa"},"tenant_id":"acme"},"nbf":1767225600,"sub":"system:serviceaccount:default:fixture-sa"}
pub const EXPIRED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjoxMDAwMDAwMDAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoxNzY3MjI1NjAwLCJzdWIiOiJzeXN0ZW06c2VydmljZWFjY291bnQ6ZGVmYXVsdDpmaXh0dXJlLXNhIn0.aB7vZgGWz5Nf_art03KnSKIJq8Lbx1iieyRACKnYUdQ";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":["https://api.example.com"],"iat":1767225600,"iss":"https://issuer.example.com","jti":"6a1f0c3e-2b4d-4e5f-8a7b-9c0d1e2f3a4b","kubernetes.io":{"namespace":"default","serviceaccount":{"name":"fixture-sa","uid":"uid-default-fixture-sa"},"tenant_id":"acme"},"nbf":1767225600,"sub":"system:serviceaccount:default:fixture-sa"}
pub const NO_EXP: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiaWF0IjoxNzY3MjI1NjAwLCJpc3MiOiJodHRwczovL2lzc3Vlci5leGFtcGxlLmNvbSIsImp0aSI6IjZhMWYwYzNlLTJiNGQtNGU1Zi04YTdiLTljMGQxZTJmM2E0YiIsImt1YmVybmV0ZXMuaW8iOnsibmFtZXNwYWNlIjoiZGVmYXVsdCIsInNlcnZpY2VhY2NvdW50Ijp7Im5hbWUiOiJmaXh0dXJlLXNhIiwidWlkIjoidWlkLWRlZmF1bHQtZml4dHVyZS1zYSJ9LCJ0ZW5hbnRfaWQiOiJhY21lIn0sIm5iZiI6MTc2NzIyNTYwMCwic3ViIjoic3lzdGVtOnNlcnZpY2VhY2NvdW50OmRlZmF1bHQ6Zml4dHVyZS1zYSJ9.tBkQcGsSjWaS5Z_DJn70QRdmLkprcPE4JtcW4VytNVA";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":["https://api.example.com"],"exp":"4102444800","iat":1767225600,"iss":"https://issuer.example.com","jti":"6a1f0c3e-2b4d-4e5f-8a7b-9c0d1e2f3a4b","kubernetes.io":{"namespace":"default","serviceaccount":{"name":"fixture-sa","uid":"uid-default-fixture-sa"},"tenant_id":"acme"},"nbf":1767225600,"sub":"system:serviceaccount:default:fixture-sa"}
pub const EXP_TEXT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjoiNDEwMjQ0NDgwMCIsImlhdCI6MTc2NzIyNTYwMCwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5jb20iLCJqdGkiOiI2YTFmMGMzZS0yYjRkLTRlNWYtOGE3Yi05YzBkMWUyZjNhNGIiLCJrdWJlcm5ldGVzLmlvIjp7Im5hbWVzcGFjZSI6ImRlZmF1bHQiLCJzZXJ2aWNlYWNjb3VudCI6eyJuYW1lIjoiZml4dHVyZS1zYSIsInVpZCI6InVpZC1kZWZhdWx0LWZpeHR1cmUtc2EifSwidGVuYW50X2lkIjoiYWNtZSJ9LCJuYmYiOjE3NjcyMjU2MDAsInN1YiI6InN5c3RlbTpzZXJ2aWNlYWNjb3VudDpkZWZhdWx0OmZpeHR1cmUtc2EifQ.KO9tf2ww1m8RXtMvQgGMmhHqYmWpPN6c2ufiHmtLQH0";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":["https://api.example.com"],"exp":-1,"iat":1767225600,"iss":"https://issuer.example.com","jti":"6a1f0c3e-2b4d-4e5f-8a7b-9c0d1e2f3a4b","kubernetes.io":{"namespace":"default","serviceaccount":{"name":"fixture-sa","uid":"uid-default-fixture-sa"},"tenant_id":"acme"},"nbf":1767225600,"sub":"system:serviceaccount:default:fixture-sa"}
pub const EXP_NEGATIVE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjotMSwiaWF0IjoxNzY3MjI1NjAwLCJpc3MiOiJodHRwczovL2lzc3Vlci5leGFtcGxlLmNvbSIsImp0aSI6IjZhMWYwYzNlLTJiNGQtNGU1Zi04YTdiLTljMGQxZTJmM2E0YiIsImt1YmVybmV0ZXMuaW8iOnsibmFtZXNwYWNlIjoiZGVmYXVsdCIsInNlcnZpY2VhY2NvdW50Ijp7Im5hbWUiOiJmaXh0dXJlLXNhIiwidWlkIjoidWlkLWRlZmF1bHQtZml4dHVyZS1zYSJ9LCJ0ZW5hbnRfaWQiOiJhY21lIn0sIm5iZiI6MTc2NzIyNTYwMCwic3ViIjoic3lzdGVtOnNlcnZpY2VhY2NvdW50OmRlZmF1bHQ6Zml4dHVyZS1zYSJ9.VvuTMMqTFbiBqzsm2bc-wnXr1fzcPAeYl3Vy3dQXCjQ";

// `nbf` 4102358400 is 2099-12-31T00:00:00Z.
// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":["https://api.example.com"],"exp":4102444800,"iat":1767225600,"iss":"https://issuer.example.com","jti":"6a1f0c3e-2b4d-4e5f-8a7b-9c0d1e2f3a4b","kubernetes.io":{"namespace":"default","serviceaccount":{"name":"fixture-sa","uid":"uid-default-fixture-sa"},"tenant_id":"acme"},"nbf":4102358400,"sub":"system:serviceaccount:default:fixture-sa"}
pub const NBF_FUTURE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjo0MTAyMzU4NDAwLCJzdWIiOiJzeXN0ZW06c2VydmljZWFjY291bnQ6ZGVmYXVsdDpmaXh0dXJlLXNhIn0.N9wGNq2pU1ookS2fvMiOG63z6U_2CTd8Nu0FekBc-Zk";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":["https://api.example.com"],"exp":4102444800,"iat":1767225600,"iss":"https://issuer.example.com","jti":"6a1f0c3e-2b4d-4e5f-8a7b-9c0d1e2f3a4b","kubernetes.io":{"namespace":"default","serviceaccount":{"name":"fixture-sa","uid":"uid-default-fixture-sa"},"tenant_id":"acme"},"nbf":"1767225600","sub":"system:serviceaccount:default:fixture-sa"}
pub const NBF_TEXT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoiMTc2NzIyNTYwMCIsInN1YiI6InN5c3RlbTpzZXJ2aWNlYWNjb3VudDpkZWZhdWx0OmZpeHR1cmUtc2EifQ.eytpxaLoWdaCy4d3n22Q8NirwOtcSTfp5w_-EUJQpNo";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":["https://api.example.com"],"exp":4102444800,"iat":1767225600,"iss":"https://issuer.example.com","jti":"6a1f0c3e-2b4d-4e5f-8a7b-9c0d1e2f3a4b","kubernetes.io":{"namespace":"default","serviceaccount":{"name":"fixture-sa","uid":"uid-default-fixture-sa"},"tenant_id":"acme"},"nbf":-5,"sub":"system:serviceaccount:default:fixture-sa"}
pub const NBF_NEGATIVE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjotNSwic3ViIjoic3lzdGVtOnNlcnZpY2VhY2NvdW50OmRlZmF1bHQ6Zml4dHVyZS1zYSJ9.ef05kSYIfjGEyOWiwicfF4Xaxnf6bP9eX0LgwZF_4k4";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":["https://api.example.com"],"exp":4102444800,"iat":1767225600,"iss":"https://other-issuer.example.net","jti":"6a1f0c3e-2b4d-4e5f-8a7b-9c0d1e2f3a4b","kubernetes.io":{"namespace":"default","serviceaccount":{"name":"fixture-sa","uid":"uid-default-fixture-sa"},"tenant_id":"acme"},"nbf":1767225600,"sub":"system:serviceaccount:default:fixture-sa"}
pub const OTHER_ISSUER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vb3RoZXItaXNzdWVyLmV4YW1wbGUubmV0IiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoxNzY3MjI1NjAwLCJzdWIiOiJzeXN0ZW06c2VydmljZWFjY291bnQ6ZGVmYXVsdDpmaXh0dXJlLXNhIn0.J4B8VacpGAsCdi-gvI9GARi5NySSCK0g4xYEQriOnZk";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":["someone-else","another"],"exp":4102444800,"iat":1767225600,"iss":"https://issuer.example.com","jti":"6a1f0c3e-2b4d-4e5f-8a7b-9c0d1e2f3a4b","kubernetes.io":{"namespace":"default","serviceaccount":{"name":"fixture-sa","uid":"uid-default-fixture-sa"},"tenant_id":"acme"},"nbf":1767225600,"sub":"system:serviceaccount:default:fixture-sa"}
pub const OTHER_AUDIENCES: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsic29tZW9uZS1lbHNlIiwiYW5vdGhlciJdLCJleHAiOjQxMDI0NDQ4MDAsImlhdCI6MTc2NzIyNTYwMCwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5jb20iLCJqdGkiOiI2YTFmMGMzZS0yYjRkLTRlNWYtOGE3Yi05YzBkMWUyZjNhNGIiLCJrdWJlcm5ldGVzLmlvIjp7Im5hbWVzcGFjZSI6ImRlZmF1bHQiLCJzZXJ2aWNlYWNjb3VudCI6eyJuYW1lIjoiZml4dHVyZS1zYSIsInVpZCI6InVpZC1kZWZhdWx0LWZpeHR1cmUtc2EifSwidGVuYW50X2lkIjoiYWNtZSJ9LCJuYmYiOjE3NjcyMjU2MDAsInN1YiI6InN5c3RlbTpzZXJ2aWNlYWNjb3VudDpkZWZhdWx0OmZpeHR1cmUtc2EifQ.buJWpuYUp1eBxyO98fNvfO26hHz1VuN9ScRxuALuIA8";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":[],"exp":4102444800,"iat":1767225600,"iss":"https://issuer.example.com","jti":"6a1f0c3e-2b4d-4e5f-8a7b-9c0d1e2f3a4b","kubernetes.io":{"namespace":"default","serviceaccount":{"name":"fixture-sa","uid":"uid-default-fixture-sa"},"tenant_id":"acme"},"nbf":1767225600,"sub":"system:serviceaccount:default:fixture-sa"}
pub const NO_AUDIENCES: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOltdLCJleHAiOjQxMDI0NDQ4MDAsImlhdCI6MTc2NzIyNTYwMCwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5jb20iLCJqdGkiOiI2YTFmMGMzZS0yYjRkLTRlNWYtOGE3Yi05YzBkMWUyZjNhNGIiLCJrdWJlcm5ldGVzLmlvIjp7Im5hbWVzcGFjZSI6ImRlZmF1bHQiLCJzZXJ2aWNlYWNjb3VudCI6eyJuYW1lIjoiZml4dHVyZS1zYSIsInVpZCI6InVpZC1kZWZhdWx0LWZpeHR1cmUtc2EifSwidGVuYW50X2lkIjoiYWNtZSJ9LCJuYmYiOjE3NjcyMjU2MDAsInN1YiI6InN5c3RlbTpzZXJ2aWNlYWNjb3VudDpkZWZhdWx0OmZpeHR1cmUtc2EifQ.WCENxzp8RFYa69goQWiFjp0rQC3Dqy0wusTs3E7JtYY";

// `VALID` without its signature part and the dot before it.
pub const TWO_PARTS: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoxNzY3MjI1NjAwLCJzdWIiOiJzeXN0ZW06c2VydmljZWFjY291bnQ6ZGVmYXVsdDpmaXh0dXJlLXNhIn0";

// `VALID` with the base64url form of `not json` in place of the header.
pub const HEADER_NOT_JSON: &str = "bm90IGpzb24.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoxNzY3MjI1NjAwLCJzdWIiOiJzeXN0ZW06c2VydmljZWFjY291bnQ6ZGVmYXVsdDpmaXh0dXJlLXNhIn0.Op2UdR2qgodOcUfy_5tWYDhjGJJ_31M3b0P6FC5xTvo";

// The signature is the one for exactly this text.
// header: {"typ":"JWT","alg":"HS256"}
// claims: not json
pub const CLAIMS_NOT_JSON: &str =
    "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.bm90IGpzb24.O0vTNDM5cIRw2BHGvT1nEEya9ASu1o-6_IR7k58vYsY";

// `VALID` with nothing after the second dot.
pub const SIGNATURE_EMPTY: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoxNzY3MjI1NjAwLCJzdWIiOiJzeXN0ZW06c2VydmljZWFjY291bnQ6ZGVmYXVsdDpmaXh0dXJlLXNhIn0.";

// `VALID` with `!!!` in place of the signature.
pub const SIGNATURE_NOT_BASE64: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoxNzY3MjI1NjAwLCJzdWIiOiJzeXN0ZW06c2VydmljZWFjY291bnQ6ZGVmYXVsdDpmaXh0dXJlLXNhIn0.!!!";

// `VALID` without the last two characters of its signature.
pub const SIGNATURE_SHORTENED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoxNzY3MjI1NjAwLCJzdWIiOiJzeXN0ZW06c2VydmljZWFjY291bnQ6ZGVmYXVsdDpmaXh0dXJlLXNhIn0.Op2UdR2qgodOcUfy_5tWYDhjGJJ_31M3b0P6FC5xT";

// The claims of `VALID` under the header {"typ":"JWT","alg":"HS256","ver":1}.
pub const HEADER_EXTRA_NUMBER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiIsInZlciI6MX0.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoxNzY3MjI1NjAwLCJzdWIiOiJzeXN0ZW06c2VydmljZWFjY291bnQ6ZGVmYXVsdDpmaXh0dXJlLXNhIn0.yauG4aVNJuqObhJWi8uRV0lu3AqJ4KwJj2bgudEilCo";

// The claims of `VALID` under the header {"typ":"JWT","alg":"HS256","ver":"1"}.
pub const HEADER_EXTRA_TEXT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiIsInZlciI6IjEifQ.eyJhdWQiOlsiaHR0cHM6Ly9hcGkuZXhhbXBsZS5jb20iXSwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3NjcyMjU2MDAsImlzcyI6Imh0dHBzOi8vaXNzdWVyLmV4YW1wbGUuY29tIiwianRpIjoiNmExZjBjM2UtMmI0ZC00ZTVmLThhN2ItOWMwZDFlMmYzYTRiIiwia3ViZXJuZXRlcy5pbyI6eyJuYW1lc3BhY2UiOiJkZWZhdWx0Iiwic2VydmljZWFjY291bnQiOnsibmFtZSI6ImZpeHR1cmUtc2EiLCJ1aWQiOiJ1aWQtZGVmYXVsdC1maXh0dXJlLXNhIn0sInRlbmFudF9pZCI6ImFjbWUifSwibmJmIjoxNzY3MjI1NjAwLCJzdWIiOiJzeXN0ZW06c2VydmljZWFjY291bnQ6ZGVmYXVsdDpmaXh0dXJlLXNhIn0.gM9yhd0wTKFpfOkw-S7M__BxDXMwmXIJxnjQsgtFz-A";
