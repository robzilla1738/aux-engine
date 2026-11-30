//! Test-only TLS fixtures: a self-signed localhost certificate generated once
//! with openssl for loopback integration tests. Never used in production paths.

/// PEM-encoded self-signed certificate for `localhost`/`127.0.0.1`.
pub(crate) const TEST_CERT_PEM: &str = r"-----BEGIN CERTIFICATE-----
MIIDFTCCAf2gAwIBAgIUDXUkf6z6wiAPqMUuPw1383fZ+NkwDQYJKoZIhvcNAQEL
BQAwFDESMBAGA1UEAwwJbG9jYWxob3N0MB4XDTI2MTEzMDA1MzYzOVoXDTM2MTEy
NzA1MzYzOVowFDESMBAGA1UEAwwJbG9jYWxob3N0MIIBIjANBgkqhkiG9w0BAQEF
AAOCAQ8AMIIBCgKCAQEAn2zZb/OHt2uK+QsIPxeaoCkJMTxQ+lMOCzv20sKdL7qH
Y0Q7u4erW+9VsV4eqQHGyWr/Wf3/dKU8zGY82BM6hCxygzXqXi2UNuQzIRiqoIK2
vrjJ1rItRE9o53UZSAZL1tFltl/gPmXdkZEvtzcMZpQHBm8rIvl3YaS8MxDBcAMk
pxqCOGgKsylT6v7PeGugshW2pOGwWjV3RJ9jsKR8Zh9equAYWO5/7Fm+92i6FHuI
Ih+u2cUSOsakwwo+WQmduhEGhHGuXAKibK1ie+5QiS2hWilbMN4NcPx3+CZo8X00
FvO2CF3pFk3Ij/JgT8x5EW9FlErVPqA3PedpviFMXwIDAQABo18wXTAdBgNVHQ4E
FgQU2iTR8pRWH3AK1ZOaaX8ZS5nKLd0wDwYDVR0TAQH/BAUwAwEB/zArBgNVHREE
JDAigglsb2NhbGhvc3SCD2xvY2FsaG9zdC5sb2NhbIcEfwAAATANBgkqhkiG9w0B
AQsFAAOCAQEAO8LGmDdK4i70RLAnP+FVHhHZruZoFV861pzhWq+l3Xd7L7qmEObE
Zwbp9H43UhdCtZjRKRzdCwE2GE/4NFtaGpHHNFdv+gv0OmPmBY1YkHDsA31Nw8ck
7ya8j+FfDwl40qpDlzSH9SXskL07KvOfUt4fgrmyDFe/coqblPg2RPgT06UzvkHJ
EizSGxzC0i9UmoWRvhYYfcBDxzi6fcPCrckB+096vm5fIYOpqicmzGKCuZV14O/C
Xqd6F6iI2H73bwuVI79UPJqQ2udMLZZouQa4QuDX7gDGcY3FBD96xTFINmi4tcH+
E2FnoxCHSPHB4rorHEpEsDPvLuAjsmSoPg==
-----END CERTIFICATE-----";

/// PEM-encoded PKCS#8 private key for [`TEST_CERT_PEM`].
pub(crate) const TEST_KEY_PEM: &str = r"-----BEGIN PRIVATE KEY-----
MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQCfbNlv84e3a4r5
Cwg/F5qgKQkxPFD6Uw4LO/bSwp0vuodjRDu7h6tb71WxXh6pAcbJav9Z/f90pTzM
ZjzYEzqELHKDNepeLZQ25DMhGKqggra+uMnWsi1ET2jndRlIBkvW0WW2X+A+Zd2R
kS+3NwxmlAcGbysi+XdhpLwzEMFwAySnGoI4aAqzKVPq/s94a6CyFbak4bBaNXdE
n2OwpHxmH16q4BhY7n/sWb73aLoUe4giH67ZxRI6xqTDCj5ZCZ26EQaEca5cAqJs
rWJ77lCJLaFaKVsw3g1w/Hf4JmjxfTQW87YIXekWTciP8mBPzHkRb0WUStU+oDc9
52m+IUxfAgMBAAECggEAJqGBJNQNoGACWmuWcXdeRA39iL01YBsNDaLXoeV/okeg
M+keUkhDOTFLAgItCsX/7eGsA5n9Mz4w99SUTMWICewdSXcglfaUciKk0xG/kspp
zthHLGubdXCKmn9xA1dnPCQcce9UjrovUO0t80b3Dcoz05bPjJeHmpUI95TJUsNG
PvP6AhHgPZVZm44QcnNCeri6FChbOp4Hras68+SaqsVeJuLi937Nb++6kCWYjwA+
QGcCPMc7+dIkhcY++sy/FNitRF0SKr3GAaFpNJPHlCEFQvBHAE3+98hdAMuoLwhu
ayvu3frjJItYno/4y/vVHSEhDQocOFj+MObHUfOIoQKBgQDRj9KXF5af5Yt+YOhk
vCWtg7E6YGjvFRfXwUw1+DpQ/JUbgTaMmIpbYDdAMKaVE6NAkStON6o5joESJ/TV
z5tvPcC+BmK4ndxjnUWNpDuSchvSEoLsLfvf4wai5el7Bl13P9gaKz19RTIErFQk
jatLcvR+cCow8JpTRX1wM6AVYQKBgQDCwNb6xbUYwlKfD+JU9vCqhNGXbJSOcVqe
MBrV+ZzeBS6WPkFnBeoEBUjxP9YMx+UI52VjJLRpy8LUqRRx8T37xwLpV1Lf6zT1
k6YK7Tw9LT/oYUfrs4PH0n+2qmVX8oNpLooKf920dNoB5+Fmvnv7myvG55fCYtjd
mLEHqKb5vwKBgFqnzCM+uhNb2teGFqKVXftNEBs/38Ulq9XTMiPayWeFjP+EC1QR
HTFgUyZ6pWWyRBpHcqN4ozQY+K8hB+KC2CvsW/gYjRZufAu/2nnmxTqaEHz1Mxv2
3JJDBPjtWu60lzRiMxtG/2e0ymmJHzFc8/BEv43++dGIFErXseca/jKhAoGBAMEL
aY1V4HbUWBV3J0BVLqW31hGk/XRchBh9Unx7WrTwqgcfWrEGObsWigEo58HveuXi
iKtHvNWJtmwZ1TxEhs5FrGsjtfBjMzGh01rNYYK6kbiEhUfrv1qZGyMzsBUHPJ9M
FGTn7hlsIpT1BoZTlo4Gd9RHyDRUyuaM7h3LXQf9AoGAdgcWOzhU6L+CtEwjvWvt
IulpNAilTZmbQ32pT+g+AYy5U/xCpzBI0J1tTpbirw7otXLLRUQqEMl8XRl0QTsN
f8CqPYlb9iW4cDFRf2qgyQAKmman/UoZ4igzuBrteuDqn39BJWk/jpZJZAPtWlHR
2u5Hj9CrjQD8wfJk3DGDqrc=
-----END PRIVATE KEY-----";

/// Decodes the base64 payload of one PEM block.
#[must_use]
pub(crate) fn pem_block_bytes(pem: &str) -> Vec<u8> {
    let mut base64 = String::new();
    let mut inside = false;
    for line in pem.lines() {
        if line.starts_with("-----BEGIN") {
            inside = true;
        } else if line.starts_with("-----END") {
            break;
        } else if inside {
            base64.push_str(line.trim());
        }
    }
    base64_decode(&base64)
}

/// Minimal RFC 4648 base64 decoder for PEM fixtures.
#[must_use]
pub(crate) fn base64_decode(input: &str) -> Vec<u8> {
    fn value(byte: u8) -> u32 {
        match byte {
            b'A'..=b'Z' => u32::from(byte) - u32::from(b'A'),
            b'a'..=b'z' => u32::from(byte) - u32::from(b'a') + 26,
            b'0'..=b'9' => u32::from(byte) - u32::from(b'0') + 52,
            b'+' => 62,
            b'/' => 63,
            _ => 0,
        }
    }
    let mut out = Vec::new();
    let mut accumulator = 0u32;
    let mut bits = 0u32;
    for byte in input.bytes() {
        if byte == b'=' || byte.is_ascii_whitespace() {
            continue;
        }
        accumulator = (accumulator << 6) | value(byte);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((accumulator >> bits) & 0xFF).unwrap_or(0));
        }
    }
    out
}
