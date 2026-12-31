use wreq::Emulation;
use wreq::Group;
use wreq::http2::{
  HeadersDependency, HeadersPriority, Http2Options, PseudoId, PseudoOrder, SettingId, SettingsOrder,
};
use wreq::tls::compress::CertificateCompressor;
use wreq::tls::{AlpsProtocol, EchGrease, EchGreaseAead, Tls13Cipher, TlsOptions, TlsVersion};
use wreq_util::emulate::compress::BrotliCompressor;

const CIPHER_LIST: &str = "TLS_AES_128_GCM_SHA256:TLS_AES_256_GCM_SHA384:TLS_CHACHA20_POLY1305_SHA256:TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256:TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256:TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384:TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384:TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256:TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256:TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA:TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA:TLS_RSA_WITH_AES_128_GCM_SHA256:TLS_RSA_WITH_AES_256_GCM_SHA384:TLS_RSA_WITH_AES_128_CBC_SHA:TLS_RSA_WITH_AES_256_CBC_SHA";
const CURVES: &str = "X25519MLKEM768:X25519:P-256:P-384";
const SIGALGS: &str = "mldsa44:mldsa65:mldsa87:ecdsa_secp256r1_sha256:rsa_pss_rsae_sha256:rsa_pkcs1_sha256:ecdsa_secp384r1_sha384:rsa_pss_rsae_sha384:rsa_pkcs1_sha384:rsa_pss_rsae_sha512:rsa_pkcs1_sha512";

const TLS13_CIPHERS: &[Tls13Cipher] = &[
  Tls13Cipher::AES_128_GCM_SHA256,
  Tls13Cipher::AES_256_GCM_SHA384,
  Tls13Cipher::CHACHA20_POLY1305_SHA256,
];

static BROTLI: BrotliCompressor = BrotliCompressor;
const CERTIFICATE_COMPRESSORS: &[&'static dyn CertificateCompressor] = &[&BROTLI];

fn sorted_trust_anchors() -> Vec<u8> {
  let mut ids = chromium_roots::trust_anchor_ids();
  ids.sort_unstable();
  let mut encoded = Vec::new();
  for id in ids {
    encoded.push(id.len() as u8);
    encoded.extend_from_slice(id);
  }
  encoded
}

fn tls_options() -> TlsOptions {
  TlsOptions::builder()
    .grease_enabled(true)
    .enable_ocsp_stapling(true)
    .enable_signed_cert_timestamps(true)
    .curves_list(CURVES)
    .sigalgs_list(SIGALGS)
    .cipher_list(CIPHER_LIST)
    .min_tls_version(TlsVersion::TLS_1_2)
    .max_tls_version(TlsVersion::TLS_1_3)
    .permute_extensions(true)
    .pre_shared_key(true)
    .ech_grease(Some(EchGrease::Aead(EchGreaseAead::AES_128_GCM)))
    .alps_protocols([AlpsProtocol::HTTP2])
    .alps_use_new_codepoint(true)
    .tls13_cipher_list(TLS13_CIPHERS)
    .certificate_compressors(CERTIFICATE_COMPRESSORS)
    .trust_anchors(sorted_trust_anchors())
    .grease_sigalgs_enabled(true)
    .build()
}

fn http2_options() -> Http2Options {
  Http2Options::builder()
    .initial_window_size(6291456)
    .initial_connection_window_size(15728640)
    .max_header_list_size(262144)
    .header_table_size(65536)
    .headers_priority(HeadersPriority::new(HeadersDependency::Root, 255, true))
    .headers_pseudo_order(
      PseudoOrder::builder()
        .extend([PseudoId::Method, PseudoId::Authority, PseudoId::Scheme, PseudoId::Path])
        .build(),
    )
    .settings_order(
      SettingsOrder::builder()
        .extend([
          SettingId::HeaderTableSize,
          SettingId::EnablePush,
          SettingId::MaxConcurrentStreams,
          SettingId::InitialWindowSize,
          SettingId::MaxFrameSize,
          SettingId::MaxHeaderListSize,
          SettingId::EnableConnectProtocol,
          SettingId::NoRfc7540Priorities,
        ])
        .build(),
    )
    .enable_push(false)
    .build()
}

pub fn emulation() -> Emulation {
  Emulation::builder().tls_options(tls_options()).http2_options(http2_options()).build(Group::new("chrome_159"))
}
