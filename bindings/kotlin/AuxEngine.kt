/** Kotlin/JNI binding for `libaux_engine` (C ABI version 3).
 *
 * The two C symbols come from `bindings/c/aux_engine.h` and are implemented
 * by the `ae-embed-ffi` crate. Status codes mirror the header exactly; the
 * Kotlin names are idiomatic while the wire values never drift (see
 * `bindings/check.py`).
 *
 * Loading: `System.loadLibrary("aux_engine")` then `AuxEngine.evaluate("1+2")`.
 * Each `evaluate` call runs in a fresh realm. The JNI bridge (`aux_engine_jni`)
 * forwards to `aux_engine_eval` with a caller buffer and retries once with
 * the exact size the engine reports on `TRUNCATED`.
 *
 * Spec: Aux Engine SPEC §21 (generated Kotlin/JNI bindings).
 */
package auxengine

/** Status codes returned by `aux_engine_eval`, mirroring `aux_engine.h`. */
enum class AuxEngineStatus(val code: Int) {
    OK(0),
    NULL_POINTER(1),
    INVALID_UTF8(2),
    TRUNCATED(3),
    EVAL_ERROR(4),
    INVALID_LENGTH(5),
    CONTRACT_ERROR(6);

    companion object {
        /** Maps a C status code to its enum value, or null when unknown. */
        fun fromCode(code: Int): AuxEngineStatus? =
            entries.firstOrNull { it.code == code }
    }
}

/** A failed `libaux_engine` call carrying its C status code. */
class AuxEngineError(val status: AuxEngineStatus, message: String) :
    Exception("$message (status ${status.code})")

/** One embedder session over the loaded `libaux_engine` library. */
object AuxEngine {
    /** ABI version symbol in `bindings/c/aux_engine.h`. */
    const val ABI_VERSION_SYMBOL: String = "aux_engine_abi_version"

    /** Eval symbol in `bindings/c/aux_engine.h`. */
    const val EVAL_SYMBOL: String = "aux_engine_eval"

    /** Expected ABI version from `aux_engine_abi_version`. */
    const val ABI_VERSION: Int = 1

    private external fun nativeAbiVersion(): Int
    private external fun nativeEval(expression: ByteArray, out: ByteArray): EvalResult

    /** Result of one raw native eval: status plus bytes written. */
    data class EvalResult(val status: Int, val written: Int)

    /** The engine ABI version. Must equal [ABI_VERSION]. */
    fun abiVersion(): Int = nativeAbiVersion()

    /** Evaluates one JavaScript expression and returns its value string. */
    fun evaluate(expression: String): String {
        val input: ByteArray = expression.toByteArray(Charsets.UTF_8)
        var capacity: Int = maxOf(input.size + 16, 64)
        repeat(2) {
            val out = ByteArray(capacity)
            val result: EvalResult = nativeEval(input, out)
            val status: AuxEngineStatus = AuxEngineStatus.fromCode(result.status)
                ?: throw AuxEngineError(AuxEngineStatus.EVAL_ERROR, "unknown status ${result.status}")
            when (status) {
                AuxEngineStatus.OK -> {
                    val bytes: ByteArray = out.copyOf(minOf(result.written, out.size))
                    return bytes.toString(Charsets.UTF_8)
                }
                AuxEngineStatus.TRUNCATED -> {
                    capacity = maxOf(result.written, 1)
                }
                AuxEngineStatus.NULL_POINTER,
                AuxEngineStatus.INVALID_UTF8,
                AuxEngineStatus.EVAL_ERROR,
                AuxEngineStatus.INVALID_LENGTH -> {
                    throw AuxEngineError(status, "evaluation failed")
                }
            }
        }
        throw AuxEngineError(AuxEngineStatus.TRUNCATED, "value did not fit after retry")
    }
}
