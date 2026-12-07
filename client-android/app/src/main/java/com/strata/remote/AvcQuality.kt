package com.strata.remote

internal enum class AvcQuality(val width: Int, val height: Int, val fps: Int) {
    STANDARD(1280, 720, 30),
    HIGH(1920, 1080, 60);

    companion object {
        fun select(preferHigh: Boolean, supports: (AvcQuality) -> Boolean): AvcQuality =
            if (preferHigh && supports(HIGH)) HIGH else STANDARD
    }
}
