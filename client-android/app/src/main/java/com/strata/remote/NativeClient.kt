package com.strata.remote

import androidx.annotation.Keep
import java.util.function.BooleanSupplier
import java.util.function.Consumer

@Keep
internal object NativeClient {
    init {
        System.loadLibrary("strata_android_client")
    }

    @JvmStatic external fun connect(request: String, stop: BooleanSupplier, notice: Consumer<String>): String
    @JvmStatic external fun recover(stop: BooleanSupplier, notice: Consumer<String>): Boolean
    @JvmStatic external fun poll(): ByteArray
    @JvmStatic external fun command(request: String)
    @JvmStatic external fun sendInput(events: ByteArray)
    @JvmStatic external fun movePointer(x: Int, y: Int)
    @JvmStatic external fun resetDecoder()
    @JvmStatic external fun close(awaitReceipt: Boolean): Int
}
