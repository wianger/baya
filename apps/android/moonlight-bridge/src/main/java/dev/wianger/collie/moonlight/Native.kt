package dev.wianger.collie.moonlight

/**
 * What the streaming core calls on its own threads, between a call to
 * [Native.start] and the end of [Native.stop].
 */
internal interface Sink {
    fun videoSetup(
        format: Int,
        width: Int,
        height: Int,
        fps: Int,
    ): Int

    /** A frame: its parameter sets, [config] bytes, then its picture, [length] bytes in all. */
    fun videoSubmit(
        frame: ByteArray,
        config: Int,
        length: Int,
        idr: Boolean,
        number: Int,
        presentationUs: Long,
    ): Int

    fun videoStop()

    fun videoCleanup()

    fun audioInit(
        channels: Int,
        sampleRate: Int,
        samplesPerFrame: Int,
    ): Int

    fun audioPlay(
        pcm: ShortArray,
        samples: Int,
    )

    fun audioStop()

    fun audioCleanup()

    fun stageStarting(stage: Int)

    fun stageFailed(
        stage: Int,
        error: Int,
    )

    fun started()

    fun terminated(error: Int)

    fun statusChanged(poor: Boolean)
}

/** A connection's callbacks, and the generation its [Native.start] was given. */
internal class Bound(
    val generation: Long,
    val sink: Sink,
)

/**
 * The JNI side of moonlight-common-c (src/main/cpp/bridge.c): one
 * connection in the process at a time, whose callbacks go to [bound]'s
 * sink. A connection's end is told only to the connection of its
 * generation: an end that comes late never ends the next one.
 */
internal object Native {
    init {
        System.loadLibrary("moonlight-bridge")
    }

    @Volatile
    var bound: Bound? = null

    private val sink get() = bound?.sink

    private val generations =
        java.util.concurrent.atomic
            .AtomicLong()

    /** A generation no connection had yet, for the next [start]. */
    fun nextGeneration() = generations.incrementAndGet()

    /** 0 once streaming, or the failing stage's error; blocks until then. */
    @JvmStatic
    external fun start(
        address: String,
        appVersion: String,
        gfeVersion: String?,
        rtspUrl: String?,
        codecModes: Int,
        width: Int,
        height: Int,
        fps: Int,
        bitrateKbps: Int,
        packetSize: Int,
        formats: Int,
        inputKey: ByteArray,
        inputIv: ByteArray,
        generation: Long,
    ): Int

    @JvmStatic external fun stop()

    /** Ends a [start] that has not returned, from another thread. */
    @JvmStatic external fun interrupt()

    /** What `/launch` takes from the core, appended to its query. */
    @JvmStatic external fun launchQuery(): String

    @JvmStatic external fun stageName(stage: Int): String

    @JvmStatic external fun hostFeatures(): Int

    @JvmStatic external fun touch(
        event: Int,
        pointer: Int,
        x: Float,
        y: Float,
        pressure: Float,
        major: Float,
        minor: Float,
        rotation: Int,
    ): Int

    /** Puts the pointer at ([x], [y]) of a picture [width] × [height]. */
    @JvmStatic external fun mousePosition(
        x: Short,
        y: Short,
        width: Short,
        height: Short,
    ): Int

    /** Presses or lets go of a [Mouse] button. */
    @JvmStatic external fun mouseButton(
        button: Int,
        down: Boolean,
    ): Int

    /** Turns the wheels, in 120ths of a notch: up and right positive. */
    @JvmStatic external fun scroll(
        vertical: Short,
        horizontal: Short,
    ): Int

    @JvmStatic external fun key(
        code: Short,
        down: Boolean,
        modifiers: Int,
    ): Int

    @JvmStatic external fun text(utf8: ByteArray): Int

    // The core's calls; without a sink they refuse or do nothing.

    @JvmStatic
    fun videoSetup(
        format: Int,
        width: Int,
        height: Int,
        fps: Int,
    ) = sink?.videoSetup(format, width, height, fps) ?: -1

    @JvmStatic
    fun videoSubmit(
        frame: ByteArray,
        config: Int,
        length: Int,
        idr: Boolean,
        number: Int,
        presentationUs: Long,
    ) = sink?.videoSubmit(frame, config, length, idr, number, presentationUs) ?: DR_OK

    @JvmStatic fun videoStop() = sink?.videoStop() ?: Unit

    @JvmStatic fun videoCleanup() = sink?.videoCleanup() ?: Unit

    @JvmStatic
    fun audioInit(
        channels: Int,
        sampleRate: Int,
        samplesPerFrame: Int,
    ) = sink?.audioInit(channels, sampleRate, samplesPerFrame) ?: -1

    @JvmStatic
    fun audioPlay(
        pcm: ShortArray,
        samples: Int,
    ) = sink?.audioPlay(pcm, samples) ?: Unit

    @JvmStatic fun audioStop() = sink?.audioStop() ?: Unit

    @JvmStatic fun audioCleanup() = sink?.audioCleanup() ?: Unit

    @JvmStatic fun stageStarting(stage: Int) = sink?.stageStarting(stage) ?: Unit

    @JvmStatic
    fun stageFailed(
        stage: Int,
        error: Int,
    ) = sink?.stageFailed(stage, error) ?: Unit

    @JvmStatic fun started() = sink?.started() ?: Unit

    @JvmStatic
    fun terminated(
        generation: Long,
        error: Int,
    ) = bound?.takeIf { it.generation == generation }?.sink?.terminated(error) ?: Unit

    @JvmStatic fun statusChanged(poor: Boolean) = sink?.statusChanged(poor) ?: Unit

    const val DR_OK = 0
    const val DR_NEED_IDR = -1

    const val VIDEO_FORMAT_H264 = 0x0001
    const val VIDEO_FORMAT_H265 = 0x0100
    const val VIDEO_FORMAT_MASK_H265 = 0x0F00

    /** Pen and touch events reach the host ([touch]). */
    const val FEATURE_TOUCH = 0x01

    const val ROTATION_UNKNOWN = 0xFFFF

    const val TOUCH_CANCEL_ALL = 0x07
}

/** Mouse buttons, as the core numbers them. */
object Mouse {
    const val LEFT = 0x01
    const val RIGHT = 0x03
}

/** What a touch does, as [Moonlight.Connection.touch] takes it. */
object Touch {
    const val DOWN = 0x01
    const val UP = 0x02
    const val MOVE = 0x03
    const val CANCEL = 0x04
}
