package com.strata.remote

import androidx.annotation.Keep

@Keep
interface StrataCallback {
    @Keep
    fun onEvent(kind: Int, data: ByteArray)

    @Keep
    fun onVideoFrame(
        data: ByteArray,
        flags: Int,
        codec: Int,
        ptsUs: Long,
        width: Int,
        height: Int,
    )

    @Keep
    fun onAudioPcm(samples: ShortArray)
}

@Keep
object StrataNative {
    init {
        System.loadLibrary("strata_android_client")
    }

    @JvmStatic
    external fun nativeGenerateCode(): String

    @JvmStatic
    external fun nativeValidateCode(code: String): Boolean

    @JvmStatic
    external fun nativeGroupStart(configJson: String, callback: StrataCallback): Long

    @JvmStatic
    external fun nativeGroupRemoveCard(groupHandle: Long, targetDeviceId: String): Boolean

    @JvmStatic
    external fun nativeGroupInjectLanPeer(groupHandle: Long, peerJson: String): Boolean

    @JvmStatic
    external fun nativeGroupRemoveLanPeer(groupHandle: Long, deviceId: String): Boolean

    @JvmStatic
    external fun nativeGroupDiagnoseNetwork(groupHandle: Long, turnJson: String?): Boolean

    @JvmStatic
    external fun nativeGroupDestroy(groupHandle: Long)

    @JvmStatic
    external fun nativeDiagRun(turnJson: String?, callback: StrataCallback): Boolean

    @JvmStatic
    external fun nativeTestWorker(workerUrl: String, callback: StrataCallback): Boolean

    @JvmStatic
    external fun nativeRtcConnectV5(
        groupHandle: Long,
        optionsJson: String,
        callback: StrataCallback,
    ): Long

    @JvmStatic
    external fun nativeRtcConnectAssist(optionsJson: String, callback: StrataCallback): Long

    @JvmStatic
    external fun nativeRtcConnectManual(
        groupHandle: Long,
        optionsJson: String,
        callback: StrataCallback,
    ): Long

    @JvmStatic
    external fun nativeRtcConnectHeadless(
        groupHandle: Long,
        optionsJson: String,
        callback: StrataCallback,
    ): Long

    @JvmStatic
    external fun nativeRtcDisconnect(rtcHandle: Long)

    @JvmStatic
    external fun nativeRtcNetworkChanged(rtcHandle: Long)

    @JvmStatic
    external fun nativeRtcSendInput(rtcHandle: Long, json: String): Boolean

    @JvmStatic
    external fun nativeRtcSendInputBin(rtcHandle: Long, data: ByteArray): Boolean

    @JvmStatic
    external fun nativeRtcSendMicPcm(
        rtcHandle: Long,
        pcm: ShortArray,
        samplesPerChannel: Int,
    ): Boolean

    @JvmStatic
    external fun nativeRtcRequestKeyframe(
        rtcHandle: Long,
        lastGoodFrameId: Long,
        forceIdr: Boolean,
    ): Boolean

    @JvmStatic
    external fun nativeRtcSendControl(rtcHandle: Long, json: String): Boolean

    @JvmStatic
    external fun nativeRtcSendControlStream(
        rtcHandle: Long,
        streamId: Int,
        json: String,
    ): Boolean

    @JvmStatic
    external fun nativeRtcResetAudioDecoder(rtcHandle: Long)

    @JvmStatic
    external fun nativeRtcDestroy(rtcHandle: Long)
}
