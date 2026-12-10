package com.strata.remote

import androidx.annotation.Keep

@Keep
internal object NativeAssist {
    init { System.loadLibrary("strata_android_client") }

    @JvmStatic external fun command(request: String): String
    @JvmStatic external fun frame(data: ByteArray, id: Int, timestamp: Long, key: Boolean)
}
