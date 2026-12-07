package com.strata.remote

internal object NativeAssist {
    init { System.loadLibrary("strata_android_client") }

    @JvmStatic external fun command(request: String): String
    @JvmStatic external fun frame(data: ByteArray, id: Int, timestamp: Long, key: Boolean)
}
