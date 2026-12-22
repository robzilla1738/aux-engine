#ifndef AUX_ENGINE_H
#define AUX_ENGINE_H

#include <stddef.h>
#include <stdint.h>

/* ABI version returned by aux_engine_abi_version. */
#define AUX_ENGINE_ABI_VERSION 3
/* Host contract version returned by aux_engine_contract_version. */
#define AUX_ENGINE_CONTRACT_VERSION 3

/* Status codes returned by aux_engine_eval. */
#define AUX_ENGINE_OK 0
#define AUX_ENGINE_NULL_POINTER 1
#define AUX_ENGINE_INVALID_UTF8 2
#define AUX_ENGINE_TRUNCATED 3
#define AUX_ENGINE_EVAL_ERROR 4
#define AUX_ENGINE_INVALID_LENGTH 5
/* The host contract round trip failed its self-check. */
#define AUX_ENGINE_CONTRACT_ERROR 6

#ifdef __cplusplus
extern "C" {
#endif

/* Returns AUX_ENGINE_ABI_VERSION. */
uint32_t aux_engine_abi_version(void);

/* Returns AUX_ENGINE_CONTRACT_VERSION of the ae_embed host contract. */
uint16_t aux_engine_contract_version(void);

/*
 * Drive the ae_embed host contract once from C: create a host, a view and a
 * surface, navigate, evaluate, submit and present a frame, then tear down.
 *
 * out and capacity are the caller buffer; *out_len receives the byte count.
 * This is the contract gate for a binding, not a page API. It returns
 * AUX_ENGINE_CONTRACT_ERROR when the self-check fails and the same pointer
 * and length statuses as aux_engine_eval.
 */
int32_t aux_engine_host_roundtrip(uint8_t *out, size_t capacity, size_t *out_len);

/*
 * Evaluate one UTF-8 JavaScript expression in a fresh realm.
 *
 * expression and expression_len are the source. A null expression pointer
 * returns AUX_ENGINE_NULL_POINTER. Bytes that are not UTF-8 return
 * AUX_ENGINE_INVALID_UTF8. A length above the slice limit returns
 * AUX_ENGINE_INVALID_LENGTH.
 *
 * out and capacity are the caller buffer. On AUX_ENGINE_OK the value bytes
 * are written with no trailing NUL and *out_len is that byte count. When the
 * value does not fit, out is left untouched, *out_len is the required size,
 * and the status is AUX_ENGINE_TRUNCATED.
 *
 * out_len must be non-null. A null out pointer with capacity greater than
 * zero returns AUX_ENGINE_NULL_POINTER. A null out pointer with capacity
 * zero is an empty buffer.
 *
 * JavaScript exceptions and devtools failures return AUX_ENGINE_EVAL_ERROR.
 * The function does not panic.
 */
int32_t aux_engine_eval(
    const uint8_t *expression,
    size_t expression_len,
    uint8_t *out,
    size_t capacity,
    size_t *out_len);

#ifdef __cplusplus
}
#endif

#endif /* AUX_ENGINE_H */
