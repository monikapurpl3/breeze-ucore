/* μCore's HTTPS front: BearSSL configured as the smallest server that every
 * client the app and its tools use will talk to, and the few calls the Rust
 * side (src/tls.rs) makes, so that it never needs BearSSL's structures.
 *
 * TLS 1.2 only. ECDHE_ECDSA with ChaCha20-Poly1305 (Android, iOS, browsers,
 * curl) and AES-128-GCM (Windows' own TLS, so PowerShell, has no ChaCha20 in
 * TLS 1.2). One curve, P-256, for the key exchange and for the certificate's
 * signature. One certificate, made by the deployer, which the clients pin:
 * no X.509 parsing here, no client certificates, no session cache.
 *
 * One `struct front` per connection: BearSSL's server context and its
 * half-duplex record buffer (FRONT_BUF), about 13 KB in all. HTTP/1.1
 * without pipelining is half-duplex, so one buffer serves both directions. */
/* No libc: the few of its functions BearSSL calls (memcpy, memmove, memset,
 * memcmp, strlen) are the chip ROM's and Rust's own (compiler_builtins). Do
 * not write them here: GCC turns a strlen loop into a call to strlen. */
#include <stddef.h>
#include <stdint.h>

#include "bearssl.h"

/* In front of BearSSL's own policy: a client that did not ask for the
 * board's internet name by SNI is refused right after its ClientHello,
 * before any key work and before the certificate (which names the board)
 * is sent. Scanners going through the internet's addresses one by one learn
 * nothing and cost almost nothing. */
/* The record buffer: room for records of 8 KB, half the largest TLS allows.
 * Two connections with 16 KB records do not fit beside the core's worst case
 * on a board without PSRAM (DESIGN.md); with 8 KB they do, at 143 KB of
 * 160 at the peak. The price: over HTTPS a client may put at most 8 KB in
 * one record, so a request is at most that (more than any the clients
 * make); larger ones fail with BR_ERR_TOO_LARGE. 325 is BearSSL's own
 * overhead (BR_SSL_BUFSIZE_INPUT is 16384 + 325). */
#define FRONT_BUF (8192 + 325)

struct gate {
	const br_ssl_server_policy_class *vtable;
	const br_ssl_server_policy_class **inner;
	const char *host;
};

struct front {
	br_ssl_server_context sc;
	struct gate gate;
	br_x509_certificate chain[1];
	br_ec_private_key key;
	unsigned char buf[FRONT_BUF];
};

static int same_name(const char *a, const char *b)
{
	for (;; a++, b++) {
		int x = *a, y = *b;
		if (x >= 'A' && x <= 'Z') x += 32;
		if (y >= 'A' && y <= 'Z') y += 32;
		if (x != y) return 0;
		if (x == 0) return 1;
	}
}

static int gate_choose(const br_ssl_server_policy_class **pctx,
	const br_ssl_server_context *cc, br_ssl_server_choices *choices)
{
	const struct gate *g = (const struct gate *)pctx;
	if (g->host[0] && !same_name(br_ssl_engine_get_server_name(&cc->eng), g->host)) return 0;
	return (*g->inner)->choose(g->inner, cc, choices);
}

static uint32_t gate_do_keyx(const br_ssl_server_policy_class **pctx, unsigned char *data, size_t *len)
{
	const struct gate *g = (const struct gate *)pctx;
	return (*g->inner)->do_keyx(g->inner, data, len);
}

static size_t gate_do_sign(const br_ssl_server_policy_class **pctx, unsigned algo_id,
	unsigned char *data, size_t hv_len, size_t len)
{
	const struct gate *g = (const struct gate *)pctx;
	return (*g->inner)->do_sign(g->inner, algo_id, data, hv_len, len);
}

static const br_ssl_server_policy_class GATE = {
	sizeof(struct gate), gate_choose, gate_do_keyx, gate_do_sign
};

static const uint16_t SUITES[] = {
	BR_TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
	BR_TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
};

size_t front_size(void) { return sizeof(struct front); }

/* `cert` (DER), `key` (the raw 32-byte P-256 private scalar) and `host` (the
 * one name served, NUL-terminated; "" serves any, for a board reached by its
 * address, which no client sends as SNI) must outlive the connection; `seed`
 * is fresh randomness from the chip. */
void front_init(struct front *f, const unsigned char *cert, size_t cert_len,
	const unsigned char *key, size_t key_len, const char *host,
	const unsigned char *seed, size_t seed_len)
{
	br_ssl_server_context *sc = &f->sc;
	br_ssl_engine_context *e = &sc->eng;
	f->chain[0].data = (unsigned char *)cert;
	f->chain[0].data_len = cert_len;
	f->key.curve = BR_EC_secp256r1;
	f->key.x = (unsigned char *)key;
	f->key.xlen = key_len;
	br_ssl_server_zero(sc);
	br_ssl_engine_set_versions(e, BR_TLS12, BR_TLS12);
	br_ssl_engine_set_suites(e, SUITES, sizeof SUITES / sizeof SUITES[0]);
	br_ssl_engine_set_ec(e, &br_ec_p256_m15);
	br_ssl_engine_set_hash(e, br_sha256_ID, &br_sha256_vtable);
	br_ssl_engine_set_prf_sha256(e, &br_tls12_sha256_prf);
	br_ssl_engine_set_chacha20(e, &br_chacha20_ct_run);
	br_ssl_engine_set_poly1305(e, &br_poly1305_ctmul32_run);
	br_ssl_engine_set_chapol(e, &br_sslrec_in_chapol_vtable, &br_sslrec_out_chapol_vtable);
	br_ssl_engine_set_aes_ctr(e, &br_aes_ct_ctr_vtable);
	br_ssl_engine_set_ghash(e, &br_ghash_ctmul32);
	br_ssl_engine_set_gcm(e, &br_sslrec_in_gcm_vtable, &br_sslrec_out_gcm_vtable);
	br_ssl_server_set_single_ec(sc, f->chain, 1, &f->key, BR_KEYTYPE_SIGN, BR_KEYTYPE_EC,
		&br_ec_p256_m15, &br_ecdsa_i15_sign_asn1);
	f->gate.vtable = &GATE;
	f->gate.inner = sc->policy_vtable;
	f->gate.host = host;
	sc->policy_vtable = &f->gate.vtable;
	br_ssl_engine_set_buffer(e, f->buf, sizeof f->buf, 0);
	br_ssl_engine_inject_entropy(e, seed, seed_len);
	br_ssl_server_reset(sc);
}

/* Bytes from the socket into the engine; how many it took (0: not now). */
size_t front_feed(struct front *f, const unsigned char *in, size_t n)
{
	size_t len;
	unsigned char *b;
	if (!(br_ssl_engine_current_state(&f->sc.eng) & BR_SSL_RECVREC)) return 0;
	b = br_ssl_engine_recvrec_buf(&f->sc.eng, &len);
	if (len > n) len = n;
	for (size_t i = 0; i < len; i++) b[i] = in[i];
	br_ssl_engine_recvrec_ack(&f->sc.eng, len);
	return len;
}

/* Bytes the engine has for the socket, up to `cap`; how many were taken. */
size_t front_drain(struct front *f, unsigned char *out, size_t cap)
{
	size_t len;
	unsigned char *b;
	if (!(br_ssl_engine_current_state(&f->sc.eng) & BR_SSL_SENDREC)) return 0;
	b = br_ssl_engine_sendrec_buf(&f->sc.eng, &len);
	if (len > cap) len = cap;
	for (size_t i = 0; i < len; i++) out[i] = b[i];
	br_ssl_engine_sendrec_ack(&f->sc.eng, len);
	return len;
}

/* Decrypted application bytes, up to `cap`. */
size_t front_read(struct front *f, unsigned char *out, size_t cap)
{
	size_t len;
	unsigned char *b;
	if (!(br_ssl_engine_current_state(&f->sc.eng) & BR_SSL_RECVAPP)) return 0;
	b = br_ssl_engine_recvapp_buf(&f->sc.eng, &len);
	if (len > cap) len = cap;
	for (size_t i = 0; i < len; i++) out[i] = b[i];
	br_ssl_engine_recvapp_ack(&f->sc.eng, len);
	return len;
}

/* Application bytes to encrypt, sent at once; how many were taken. */
size_t front_write(struct front *f, const unsigned char *in, size_t n)
{
	size_t len;
	unsigned char *b;
	if (!(br_ssl_engine_current_state(&f->sc.eng) & BR_SSL_SENDAPP)) return 0;
	b = br_ssl_engine_sendapp_buf(&f->sc.eng, &len);
	if (len > n) len = n;
	for (size_t i = 0; i < len; i++) b[i] = in[i];
	br_ssl_engine_sendapp_ack(&f->sc.eng, len);
	br_ssl_engine_flush(&f->sc.eng, 0);
	return len;
}

/* BR_SSL_CLOSED (1), BR_SSL_SENDREC (2), BR_SSL_RECVREC (4), BR_SSL_SENDAPP
 * (8), BR_SSL_RECVAPP (16). */
unsigned front_state(struct front *f) { return br_ssl_engine_current_state(&f->sc.eng); }

/* Start an orderly close (close_notify). */
void front_close(struct front *f) { br_ssl_engine_close(&f->sc.eng); }
