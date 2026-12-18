// The JNI side of the streaming core: moonlight-common-c's callbacks go to
// the static methods of dev.wianger.collie.moonlight.Native, and its calls
// come from there. Audio is decoded here with Opus; video goes to Kotlin's
// MediaCodec whole, its parameter sets first.

#include <jni.h>

#include <pthread.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include <android/log.h>
#if defined(__aarch64__)
#include <asm/hwcap.h>
#include <sys/auxv.h>
#endif

#include <Limelight.h>
#include <PlatformThreads.h>
#include <opus_multistream.h>

#define TAG "moonlight"

// The core tells a connection's end on a thread it starts and never joins
// ("AsyncTerm"), which reads the callback and the error only once it runs:
// late, it would tell the next connection that it ended. Each such thread is
// made through __wrap_PltCreateThread with the connection it belongs to, and
// runs only while that connection is still the one; a stop waits for those
// that run, so no end is told after it.
static pthread_mutex_t Ends = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t EndsDone = PTHREAD_COND_INITIALIZER;
// Counts connections: the one started last.
static unsigned long Generation;
// The last connection was stopped (or never started): no end is told.
static bool Between = true;
// Termination threads made and not yet ended.
static int EndsRunning;

#define DRAIN_MS 2000

static JavaVM* Vm;
static pthread_key_t EnvKey;
static pthread_once_t EnvKeyOnce = PTHREAD_ONCE_INIT;

static jclass Native;
static jmethodID VideoSetup;
static jmethodID VideoSubmit;
static jmethodID VideoStop;
static jmethodID VideoCleanup;
static jmethodID AudioInit;
static jmethodID AudioPlay;
static jmethodID AudioStop;
static jmethodID AudioCleanup;
static jmethodID StageStarting;
static jmethodID StageFailed;
static jmethodID Started;
static jmethodID Terminated;
static jmethodID StatusChanged;

// Owned by the decoder thread between setup and cleanup.
static jbyteArray Frame;
static jsize FrameCapacity;

// Owned by the audio thread between init and cleanup.
static OpusMSDecoder* Opus;
static OPUS_MULTISTREAM_CONFIGURATION OpusConfig;
static jshortArray Pcm;

static void detach(void* env) {
    (void)env;
    (*Vm)->DetachCurrentThread(Vm);
}

static void make_key(void) {
    pthread_key_create(&EnvKey, detach);
}

// This thread's JNIEnv: the core's threads attach on their first call and
// detach as they end.
static JNIEnv* env_here(void) {
    JNIEnv* env;
    if ((*Vm)->GetEnv(Vm, (void**)&env, JNI_VERSION_1_6) == JNI_OK) {
        return env;
    }
    pthread_once(&EnvKeyOnce, make_key);
    (*Vm)->AttachCurrentThread(Vm, &env, NULL);
    pthread_setspecific(EnvKey, env);
    return env;
}

// A Kotlin callback threw: it is logged there; here it is only cleared, so
// the core's thread goes on.
static bool threw(JNIEnv* env) {
    if ((*env)->ExceptionCheck(env)) {
        (*env)->ExceptionDescribe(env);
        (*env)->ExceptionClear(env);
        return true;
    }
    return false;
}

// A setup that fails reaches no cleanup from the core: what it made is let
// go here, Kotlin's side by its own cleanup, which takes a decoder that never
// ran (or none).
static int video_setup(int format, int width, int height, int fps, void* context, int flags) {
    JNIEnv* env = env_here();
    int result = (*env)->CallStaticIntMethod(env, Native, VideoSetup, format, width, height, fps);
    if (threw(env) || result != 0) {
        return -1;
    }
    FrameCapacity = 256 * 1024;
    jbyteArray local = (*env)->NewByteArray(env, FrameCapacity);
    Frame = local == NULL ? NULL : (*env)->NewGlobalRef(env, local);
    if (local != NULL) {
        (*env)->DeleteLocalRef(env, local);
    }
    if (Frame == NULL) {
        threw(env);
        FrameCapacity = 0;
        (*env)->CallStaticVoidMethod(env, Native, VideoCleanup);
        threw(env);
        return -1;
    }
    return 0;
}

static void video_stop(void) {
    JNIEnv* env = env_here();
    (*env)->CallStaticVoidMethod(env, Native, VideoStop);
    threw(env);
}

static void video_cleanup(void) {
    JNIEnv* env = env_here();
    (*env)->CallStaticVoidMethod(env, Native, VideoCleanup);
    threw(env);
    (*env)->DeleteGlobalRef(env, Frame);
    Frame = NULL;
    FrameCapacity = 0;
}

// One frame to Kotlin in one array: its parameter sets (VPS, SPS, PPS) first,
// `config` bytes long, then its picture.
static int video_submit(PDECODE_UNIT unit) {
    JNIEnv* env = env_here();
    if (unit->fullLength > FrameCapacity) {
        jbyteArray local = (*env)->NewByteArray(env, unit->fullLength);
        if (local == NULL) {
            threw(env);
            return DR_NEED_IDR;
        }
        (*env)->DeleteGlobalRef(env, Frame);
        Frame = (*env)->NewGlobalRef(env, local);
        (*env)->DeleteLocalRef(env, local);
        FrameCapacity = unit->fullLength;
    }
    jsize offset = 0;
    jsize config = 0;
    // Pass 0 copies the parameter sets, pass 1 the picture.
    for (int pass = 0; pass < 2; pass++) {
        for (PLENTRY entry = unit->bufferList; entry != NULL; entry = entry->next) {
            bool picture = entry->bufferType == BUFFER_TYPE_PICDATA;
            if (picture == (pass == 1)) {
                (*env)->SetByteArrayRegion(env, Frame, offset, entry->length, (const jbyte*)entry->data);
                offset += entry->length;
            }
        }
        if (pass == 0) {
            config = offset;
        }
    }
    int result = (*env)->CallStaticIntMethod(env, Native, VideoSubmit, Frame, config, offset,
                                             unit->frameType == FRAME_TYPE_IDR, unit->frameNumber,
                                             (jlong)unit->presentationTimeUs);
    return threw(env) ? DR_NEED_IDR : result;
}

// Undoes an audio setup that failed after Kotlin's side was made.
static void audio_undo(JNIEnv* env) {
    if (Opus != NULL) {
        opus_multistream_decoder_destroy(Opus);
        Opus = NULL;
    }
    (*env)->CallStaticVoidMethod(env, Native, AudioCleanup);
    threw(env);
}

static int audio_init(int configuration, const POPUS_MULTISTREAM_CONFIGURATION config, void* context, int flags) {
    JNIEnv* env = env_here();
    int result = (*env)->CallStaticIntMethod(env, Native, AudioInit, config->channelCount, config->sampleRate,
                                             config->samplesPerFrame);
    if (threw(env) || result != 0) {
        return -1;
    }
    int error = OPUS_OK;
    Opus = opus_multistream_decoder_create(config->sampleRate, config->channelCount, config->streams,
                                           config->coupledStreams, config->mapping, &error);
    if (Opus == NULL) {
        __android_log_print(ANDROID_LOG_ERROR, TAG, "no Opus decoder: %s", opus_strerror(error));
        audio_undo(env);
        return -1;
    }
    OpusConfig = *config;
    jshortArray local = (*env)->NewShortArray(env, config->channelCount * config->samplesPerFrame);
    Pcm = local == NULL ? NULL : (*env)->NewGlobalRef(env, local);
    if (local != NULL) {
        (*env)->DeleteLocalRef(env, local);
    }
    if (Pcm == NULL) {
        threw(env);
        audio_undo(env);
        return -1;
    }
    return 0;
}

static void audio_stop(void) {
    JNIEnv* env = env_here();
    (*env)->CallStaticVoidMethod(env, Native, AudioStop);
    threw(env);
}

static void audio_cleanup(void) {
    JNIEnv* env = env_here();
    (*env)->CallStaticVoidMethod(env, Native, AudioCleanup);
    threw(env);
    if (Opus != NULL) {
        opus_multistream_decoder_destroy(Opus);
        Opus = NULL;
    }
    if (Pcm != NULL) {
        (*env)->DeleteGlobalRef(env, Pcm);
        Pcm = NULL;
    }
}

static void audio_play(char* data, int length) {
    JNIEnv* env = env_here();
    jshort* pcm = (*env)->GetPrimitiveArrayCritical(env, Pcm, NULL);
    int frames = opus_multistream_decode(Opus, (const unsigned char*)data, length, pcm, OpusConfig.samplesPerFrame, 0);
    (*env)->ReleasePrimitiveArrayCritical(env, Pcm, pcm, frames > 0 ? 0 : JNI_ABORT);
    if (frames > 0) {
        (*env)->CallStaticVoidMethod(env, Native, AudioPlay, Pcm, frames * OpusConfig.channelCount);
        threw(env);
    }
}

static void stage_starting(int stage) {
    JNIEnv* env = env_here();
    (*env)->CallStaticVoidMethod(env, Native, StageStarting, stage);
    threw(env);
}

static void stage_failed(int stage, int error) {
    JNIEnv* env = env_here();
    (*env)->CallStaticVoidMethod(env, Native, StageFailed, stage, error);
    threw(env);
}

static void started(void) {
    JNIEnv* env = env_here();
    (*env)->CallStaticVoidMethod(env, Native, Started);
    threw(env);
}

// The connection whose end this thread tells, set by the end's trampoline:
// Kotlin hands the end only to that connection, however late it comes.
static __thread unsigned long Telling;

static void terminated(int error) {
    unsigned long generation = Telling;
    if (generation == 0) {
        pthread_mutex_lock(&Ends);
        generation = Generation;
        pthread_mutex_unlock(&Ends);
    }
    JNIEnv* env = env_here();
    (*env)->CallStaticVoidMethod(env, Native, Terminated, (jlong)generation, error);
    threw(env);
}

static void status_changed(int status) {
    JNIEnv* env = env_here();
    (*env)->CallStaticVoidMethod(env, Native, StatusChanged, status == CONN_STATUS_POOR);
    threw(env);
}

static void log_message(const char* format, ...) {
    va_list args;
    va_start(args, format);
    __android_log_vprint(ANDROID_LOG_INFO, TAG, format, args);
    va_end(args);
}

// Video is encrypted too where AES runs in hardware, as Moonlight does.
static int encryption(void) {
#if defined(__aarch64__)
    return (getauxval(AT_HWCAP) & HWCAP_AES) ? (int)ENCFLG_ALL : ENCFLG_AUDIO;
#elif defined(__x86_64__)
    __builtin_cpu_init();
    return __builtin_cpu_supports("aes") ? (int)ENCFLG_ALL : ENCFLG_AUDIO;
#else
    return ENCFLG_AUDIO;
#endif
}

struct end_context {
    ThreadEntry entry;
    void* context;
    unsigned long generation;
};

static void end_trampoline(void* raw) {
    struct end_context end = *(struct end_context*)raw;
    free(raw);
    pthread_mutex_lock(&Ends);
    bool current = !Between && end.generation == Generation;
    pthread_mutex_unlock(&Ends);
    // A stop waits for this thread, so the connection cannot change while
    // the end is told.
    if (current) {
        Telling = end.generation;
        end.entry(end.context);
        Telling = 0;
    }
    pthread_mutex_lock(&Ends);
    EndsRunning--;
    pthread_cond_broadcast(&EndsDone);
    pthread_mutex_unlock(&Ends);
}

int __real_PltCreateThread(const char* name, ThreadEntry entry, void* context, PLT_THREAD* thread);

__attribute__((visibility("hidden"))) int __wrap_PltCreateThread(const char* name, ThreadEntry entry, void* context, PLT_THREAD* thread) {
    if (strcmp(name, "AsyncTerm") != 0) {
        return __real_PltCreateThread(name, entry, context, thread);
    }
    struct end_context* end = malloc(sizeof(*end));
    if (end == NULL) {
        return -1;
    }
    end->entry = entry;
    end->context = context;
    pthread_mutex_lock(&Ends);
    end->generation = Generation;
    EndsRunning++;
    pthread_mutex_unlock(&Ends);
    int err = __real_PltCreateThread(name, end_trampoline, end, thread);
    if (err != 0) {
        free(end);
        pthread_mutex_lock(&Ends);
        EndsRunning--;
        pthread_cond_broadcast(&EndsDone);
        pthread_mutex_unlock(&Ends);
    }
    return err;
}

// No more ends are told, and those being told are waited for (a while: one
// that does not return is left, and never tells another connection's end).
static void end_connection(void) {
    pthread_mutex_lock(&Ends);
    Between = true;
    struct timespec until;
    clock_gettime(CLOCK_REALTIME, &until);
    until.tv_sec += DRAIN_MS / 1000;
    while (EndsRunning > 0) {
        if (pthread_cond_timedwait(&EndsDone, &Ends, &until) != 0) {
            __android_log_print(ANDROID_LOG_WARN, TAG, "a connection's end is still being told");
            break;
        }
    }
    pthread_mutex_unlock(&Ends);
}

JNIEXPORT jint JNI_OnLoad(JavaVM* vm, void* reserved) {
    Vm = vm;
    JNIEnv* env;
    if ((*vm)->GetEnv(vm, (void**)&env, JNI_VERSION_1_6) != JNI_OK) {
        return JNI_ERR;
    }
    jclass local = (*env)->FindClass(env, "dev/wianger/collie/moonlight/Native");
    if (local == NULL) {
        return JNI_ERR;
    }
    Native = (*env)->NewGlobalRef(env, local);
    (*env)->DeleteLocalRef(env, local);
    VideoSetup = (*env)->GetStaticMethodID(env, Native, "videoSetup", "(IIII)I");
    VideoSubmit = (*env)->GetStaticMethodID(env, Native, "videoSubmit", "([BIIZIJ)I");
    VideoStop = (*env)->GetStaticMethodID(env, Native, "videoStop", "()V");
    VideoCleanup = (*env)->GetStaticMethodID(env, Native, "videoCleanup", "()V");
    AudioInit = (*env)->GetStaticMethodID(env, Native, "audioInit", "(III)I");
    AudioPlay = (*env)->GetStaticMethodID(env, Native, "audioPlay", "([SI)V");
    AudioStop = (*env)->GetStaticMethodID(env, Native, "audioStop", "()V");
    AudioCleanup = (*env)->GetStaticMethodID(env, Native, "audioCleanup", "()V");
    StageStarting = (*env)->GetStaticMethodID(env, Native, "stageStarting", "(I)V");
    StageFailed = (*env)->GetStaticMethodID(env, Native, "stageFailed", "(II)V");
    Started = (*env)->GetStaticMethodID(env, Native, "started", "()V");
    Terminated = (*env)->GetStaticMethodID(env, Native, "terminated", "(JI)V");
    StatusChanged = (*env)->GetStaticMethodID(env, Native, "statusChanged", "(Z)V");
    if (threw(env)) {
        return JNI_ERR;
    }
    return JNI_VERSION_1_6;
}

static void copy16(JNIEnv* env, jbyteArray from, char to[16]) {
    (*env)->GetByteArrayRegion(env, from, 0, 16, (jbyte*)to);
}

JNIEXPORT jint JNICALL Java_dev_wianger_collie_moonlight_Native_start(
    JNIEnv* env, jclass type, jstring address, jstring appVersion, jstring gfeVersion, jstring rtspUrl,
    jint codecModes, jint width, jint height, jint fps, jint bitrateKbps, jint packetSize, jint formats,
    jbyteArray inputKey, jbyteArray inputIv, jlong generation) {
    SERVER_INFORMATION server;
    LiInitializeServerInformation(&server);
    server.address = (*env)->GetStringUTFChars(env, address, NULL);
    server.serverInfoAppVersion = (*env)->GetStringUTFChars(env, appVersion, NULL);
    server.serverInfoGfeVersion = gfeVersion == NULL ? NULL : (*env)->GetStringUTFChars(env, gfeVersion, NULL);
    server.rtspSessionUrl = rtspUrl == NULL ? NULL : (*env)->GetStringUTFChars(env, rtspUrl, NULL);
    server.serverCodecModeSupport = codecModes;

    STREAM_CONFIGURATION stream;
    LiInitializeStreamConfiguration(&stream);
    stream.width = width;
    stream.height = height;
    stream.fps = fps;
    stream.bitrate = bitrateKbps;
    stream.packetSize = packetSize;
    // Through the Tailnet, always: a tunnel, whatever the path.
    stream.streamingRemotely = STREAM_CFG_REMOTE;
    stream.audioConfiguration = AUDIO_CONFIGURATION_STEREO;
    stream.supportedVideoFormats = formats;
    stream.clientRefreshRateX100 = fps * 100;
    stream.colorSpace = COLORSPACE_REC_709;
    stream.colorRange = COLOR_RANGE_LIMITED;
    stream.encryptionFlags = encryption();
    copy16(env, inputKey, stream.remoteInputAesKey);
    copy16(env, inputIv, stream.remoteInputAesIv);

    CONNECTION_LISTENER_CALLBACKS listener;
    LiInitializeConnectionCallbacks(&listener);
    listener.stageStarting = stage_starting;
    listener.stageFailed = stage_failed;
    listener.connectionStarted = started;
    listener.connectionTerminated = terminated;
    listener.connectionStatusUpdate = status_changed;
    listener.logMessage = log_message;

    DECODER_RENDERER_CALLBACKS video;
    LiInitializeVideoCallbacks(&video);
    video.setup = video_setup;
    video.stop = video_stop;
    video.cleanup = video_cleanup;
    video.submitDecodeUnit = video_submit;

    AUDIO_RENDERER_CALLBACKS audio;
    LiInitializeAudioCallbacks(&audio);
    audio.init = audio_init;
    audio.stop = audio_stop;
    audio.cleanup = audio_cleanup;
    audio.decodeAndPlaySample = audio_play;
    audio.capabilities = CAPABILITY_SUPPORTS_ARBITRARY_AUDIO_DURATION;

    pthread_mutex_lock(&Ends);
    Generation = (unsigned long)generation;
    Between = false;
    pthread_mutex_unlock(&Ends);
    int result = LiStartConnection(&server, &stream, &listener, &video, &audio, NULL, 0, NULL, 0);
    if (result != 0) {
        // The core undid itself; no end of this connection is told later.
        end_connection();
    }

    (*env)->ReleaseStringUTFChars(env, address, server.address);
    (*env)->ReleaseStringUTFChars(env, appVersion, server.serverInfoAppVersion);
    if (gfeVersion != NULL) {
        (*env)->ReleaseStringUTFChars(env, gfeVersion, server.serverInfoGfeVersion);
    }
    if (rtspUrl != NULL) {
        (*env)->ReleaseStringUTFChars(env, rtspUrl, server.rtspSessionUrl);
    }
    return result;
}

JNIEXPORT void JNICALL Java_dev_wianger_collie_moonlight_Native_stop(JNIEnv* env, jclass type) {
    LiStopConnection();
    end_connection();
}

JNIEXPORT void JNICALL Java_dev_wianger_collie_moonlight_Native_interrupt(JNIEnv* env, jclass type) {
    LiInterruptConnection();
}

JNIEXPORT jstring JNICALL Java_dev_wianger_collie_moonlight_Native_launchQuery(JNIEnv* env, jclass type) {
    return (*env)->NewStringUTF(env, LiGetLaunchUrlQueryParameters());
}

JNIEXPORT jstring JNICALL Java_dev_wianger_collie_moonlight_Native_stageName(JNIEnv* env, jclass type, jint stage) {
    return (*env)->NewStringUTF(env, LiGetStageName(stage));
}

JNIEXPORT jint JNICALL Java_dev_wianger_collie_moonlight_Native_hostFeatures(JNIEnv* env, jclass type) {
    return (jint)LiGetHostFeatureFlags();
}

JNIEXPORT jint JNICALL Java_dev_wianger_collie_moonlight_Native_touch(
    JNIEnv* env, jclass type, jint event, jint pointer, jfloat x, jfloat y, jfloat pressure, jfloat major,
    jfloat minor, jint rotation) {
    return LiSendTouchEvent((uint8_t)event, (uint32_t)pointer, x, y, pressure, major, minor, (uint16_t)rotation);
}

JNIEXPORT jint JNICALL Java_dev_wianger_collie_moonlight_Native_mousePosition(
    JNIEnv* env, jclass type, jshort x, jshort y, jshort width, jshort height) {
    return LiSendMousePositionEvent(x, y, width, height);
}

JNIEXPORT jint JNICALL Java_dev_wianger_collie_moonlight_Native_mouseButton(
    JNIEnv* env, jclass type, jint button, jboolean down) {
    return LiSendMouseButtonEvent(down ? BUTTON_ACTION_PRESS : BUTTON_ACTION_RELEASE, button);
}

JNIEXPORT jint JNICALL Java_dev_wianger_collie_moonlight_Native_scroll(
    JNIEnv* env, jclass type, jshort vertical, jshort horizontal) {
    int result = 0;
    if (vertical != 0) result = LiSendHighResScrollEvent(vertical);
    if (horizontal != 0 && result == 0) result = LiSendHighResHScrollEvent(horizontal);
    return result;
}

JNIEXPORT jint JNICALL Java_dev_wianger_collie_moonlight_Native_key(
    JNIEnv* env, jclass type, jshort code, jboolean down, jint modifiers) {
    return LiSendKeyboardEvent2(code, down ? KEY_ACTION_DOWN : KEY_ACTION_UP, (char)modifiers, 0);
}

JNIEXPORT jint JNICALL Java_dev_wianger_collie_moonlight_Native_text(JNIEnv* env, jclass type, jbyteArray utf8) {
    jsize length = (*env)->GetArrayLength(env, utf8);
    jbyte* bytes = (*env)->GetByteArrayElements(env, utf8, NULL);
    // Out of memory for the copy: an exception is pending; nothing went.
    if (bytes == NULL) return -1;
    int result = LiSendUtf8TextEvent((const char*)bytes, (unsigned int)length);
    (*env)->ReleaseByteArrayElements(env, utf8, bytes, JNI_ABORT);
    return result;
}
