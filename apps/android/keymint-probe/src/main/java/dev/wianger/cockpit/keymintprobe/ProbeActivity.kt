package dev.wianger.cockpit.keymintprobe

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.graphics.Typeface
import android.os.Build
import android.os.Bundle
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyInfo
import android.security.keystore.KeyProperties
import android.util.Log
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import java.security.KeyFactory
import java.security.KeyPair
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.Signature
import java.security.spec.ECGenParameterSpec

/**
 * Decides the AdminCert signature algorithm (design §4): generates Ed25519 and
 * P-256 keys inside AndroidKeyStore (TEE and StrongBox), signs, verifies, and
 * reports where each key actually lives. Output goes to the screen and to
 * logcat under the tag [TAG].
 */
class ProbeActivity : Activity() {
    private lateinit var output: TextView
    private val report = StringBuilder()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        output =
            TextView(this).apply {
                typeface = Typeface.MONOSPACE
                textSize = 12f
                setTextIsSelectable(true)
                setPadding(24, 24, 24, 24)
            }
        val copy =
            Button(this).apply {
                text = "Copy report"
                setOnClickListener {
                    getSystemService(ClipboardManager::class.java)
                        .setPrimaryClip(ClipData.newPlainText("keymint-probe", report.toString()))
                }
            }
        val root =
            LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                fitsSystemWindows = true
                addView(copy)
                addView(ScrollView(this@ProbeActivity).apply { addView(output) })
            }
        setContentView(root)
        Thread(::runProbe, "keymint-probe").start()
    }

    private fun emit(line: String) {
        Log.i(TAG, line)
        runOnUiThread {
            report.appendLine(line)
            output.text = report
        }
    }

    private fun runProbe() {
        emit("device=${Build.MANUFACTURER} ${Build.MODEL} sdk=${Build.VERSION.SDK_INT} build=${Build.DISPLAY}")
        emit("soc=${Build.SOC_MANUFACTURER} ${Build.SOC_MODEL}")
        val features = packageManager.systemAvailableFeatures.associate { (it.name ?: "") to it.version }
        emit("feature.hardware_keystore=${features["android.hardware.hardware_keystore"] ?: "absent"}")
        emit("feature.strongbox_keystore=${features["android.hardware.strongbox_keystore"] ?: "absent"}")

        val results =
            CASES.map { case ->
                val result = runCase(case)
                emit("case ${case.name}: ${result.describe()}")
                case to result
            }

        val ed25519 = results.firstOrNull { (case, r) -> case.ed25519 && r.isHardware && r.verified != false }
        val p256 = results.filter { (case, r) -> !case.ed25519 && r.isHardware && r.verified != false }
        val verdict =
            when {
                ed25519 != null -> "ED25519 (${ed25519.first.name}, level=${ed25519.second.level})"
                p256.isNotEmpty() -> "P256 (strongbox=${if (p256.any { it.first.strongBox }) "yes" else "no"})"
                else -> "NO_HARDWARE_KEYSTORE (no key landed in TEE or StrongBox)"
            }
        emit("VERDICT: $verdict")
    }

    private fun runCase(case: Case): Result {
        val alias = "cockpit-probe-${case.name}"
        val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        return try {
            val pair = generate(case, alias)
            val message = "cockpit keymint probe ${case.name}".toByteArray()
            val signature =
                Signature.getInstance(case.signatureAlgorithm).run {
                    initSign(pair.private)
                    update(message)
                    sign()
                }
            val verified =
                runCatching {
                    Signature.getInstance(case.signatureAlgorithm).run {
                        initVerify(pair.public)
                        update(message)
                        verify(signature)
                    }
                }.getOrNull()
            Result(
                level = securityLevel(pair),
                verified = verified,
                publicKey = pair.public.encoded.toHex(),
                signature = signature.toHex(),
                message = message.toHex(),
                error = null,
            )
        } catch (e: Exception) {
            Result(level = null, verified = null, publicKey = null, signature = null, message = null, error = e)
        } finally {
            runCatching { keyStore.deleteEntry(alias) }
                .onFailure { emit("case ${case.name}: cleanup failed: $it") }
        }
    }

    private fun generate(
        case: Case,
        alias: String,
    ): KeyPair {
        val spec =
            KeyGenParameterSpec
                .Builder(alias, KeyProperties.PURPOSE_SIGN or KeyProperties.PURPOSE_VERIFY)
                .setAlgorithmParameterSpec(ECGenParameterSpec(case.curve))
                .setDigests(case.digest)
                .setIsStrongBoxBacked(case.strongBox)
                .build()
        return KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, ANDROID_KEYSTORE).run {
            initialize(spec)
            generateKeyPair()
        }
    }

    /**
     * Ed25519 private keys report their algorithm as the OID 1.3.101.112,
     * which AndroidKeyStore's KeyFactory does not accept, so try the names it
     * may register in turn.
     */
    private fun securityLevel(pair: KeyPair): String {
        val failures = mutableListOf<String>()
        for (algorithm in listOf(pair.private.algorithm, "EC", "Ed25519", "XDH").distinct()) {
            val info =
                runCatching {
                    KeyFactory
                        .getInstance(algorithm, ANDROID_KEYSTORE)
                        .getKeySpec(pair.private, KeyInfo::class.java)
                }.getOrElse {
                    failures += "$algorithm: ${it.javaClass.simpleName}"
                    continue
                }
            return when (val level = info.securityLevel) {
                KeyProperties.SECURITY_LEVEL_SOFTWARE -> "SOFTWARE"
                KeyProperties.SECURITY_LEVEL_TRUSTED_ENVIRONMENT -> "TRUSTED_ENVIRONMENT"
                KeyProperties.SECURITY_LEVEL_STRONGBOX -> "STRONGBOX"
                KeyProperties.SECURITY_LEVEL_UNKNOWN_SECURE -> "UNKNOWN_SECURE"
                else -> "UNKNOWN($level)"
            }
        }
        return "keyinfo-failed(${failures.joinToString()})"
    }

    private data class Case(
        val name: String,
        val curve: String,
        val digest: String,
        val signatureAlgorithm: String,
        val strongBox: Boolean,
    ) {
        val ed25519 get() = curve == "ed25519"
    }

    private data class Result(
        val level: String?,
        val verified: Boolean?,
        val publicKey: String?,
        val signature: String?,
        val message: String?,
        val error: Exception?,
    ) {
        val isHardware get() = level == "TRUSTED_ENVIRONMENT" || level == "STRONGBOX"

        fun describe(): String =
            if (error != null) {
                "FAILED ${error.javaClass.name}: ${error.message}"
            } else {
                "ok level=$level verified=${verified ?: "no-provider"} spki=$publicKey msg=$message sig=$signature"
            }
    }

    private companion object {
        const val TAG = "KeyMintProbe"
        const val ANDROID_KEYSTORE = "AndroidKeyStore"

        val CASES =
            listOf(
                Case("ed25519-tee", "ed25519", KeyProperties.DIGEST_NONE, "Ed25519", strongBox = false),
                Case("ed25519-strongbox", "ed25519", KeyProperties.DIGEST_NONE, "Ed25519", strongBox = true),
                Case("p256-tee", "secp256r1", KeyProperties.DIGEST_SHA256, "SHA256withECDSA", strongBox = false),
                Case("p256-strongbox", "secp256r1", KeyProperties.DIGEST_SHA256, "SHA256withECDSA", strongBox = true),
            )

        fun ByteArray.toHex(): String = joinToString("") { "%02x".format(it) }
    }
}
