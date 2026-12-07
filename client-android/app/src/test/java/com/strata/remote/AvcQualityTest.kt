package com.strata.remote

import org.junit.Assert.assertEquals
import org.junit.Test

class AvcQualityTest {
    @Test fun standardPreferenceDoesNotProbeHighQuality() {
        assertEquals(AvcQuality.STANDARD, AvcQuality.select(false) { error("Unexpected capability check") })
    }

    @Test fun usesHighQualityWhenDecoderSupportsTheRequestedSizeAndRate() {
        val result = AvcQuality.select(true) { (it.width == 1920) && (it.height == 1080) && (it.fps == 60) }
        assertEquals(AvcQuality.HIGH, result)
    }

    @Test fun requestsStandardQualityWhenOnlyThirtyFramesPerSecondAreSupported() {
        val result = AvcQuality.select(true) { it.fps <= 30 }
        assertEquals(AvcQuality.STANDARD, result)
        assertEquals(Triple(1280, 720, 30), Triple(result.width, result.height, result.fps))
    }
}
