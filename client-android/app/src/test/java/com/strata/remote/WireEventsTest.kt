package com.strata.remote

import java.nio.ByteBuffer
import java.nio.ByteOrder
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class WireEventsTest {
    @Test fun framedVideoKeepsKeyTimestampAndAccessUnit() {
        val packet = ByteBuffer.allocate(16).order(ByteOrder.LITTLE_ENDIAN)
            .put(1).putInt(11).putLong(123).put(1).put(byteArrayOf(19, 20)).array()
        val video = readEvents(packet).single() as WireEvent.Video
        assertEquals(123L, video.timestamp)
        assertTrue(video.key)
        assertArrayEquals(byteArrayOf(19, 20), video.encoded)
    }

    @Test fun readsAnInterleavedStereoAudioPacket() {
        val packet = ByteBuffer.allocate(14).order(ByteOrder.LITTLE_ENDIAN)
            .put(2).putInt(4).put(byteArrayOf(1, 2, 3, 4))
            .put(0).putInt(0).array()
        val events = readEvents(packet)
        assertArrayEquals(byteArrayOf(1, 2, 3, 4), (events[0] as WireEvent.Audio).samples)
        assertEquals(WireEvent.Control(""), events[1])
    }

    @Test(expected = IllegalArgumentException::class)
    fun rejectsTruncatedFrames() {
        readEvents(byteArrayOf(1, 20, 0, 0, 0, 12))
    }

    @Test fun clampsTouchesAndFindsAnnexBConfiguration() {
        assertEquals(0, normalizeCoordinate(-1f, 800))
        assertEquals(32768, normalizeCoordinate(400f, 800))
        assertEquals(65535, normalizeCoordinate(900f, 800))
        val (sps, pps) = avcParameterSets(byteArrayOf(0, 0, 1, 103, 12, 0, 0, 0, 1, 104, 55))!!
        assertArrayEquals(byteArrayOf(0, 0, 0, 1, 103, 12), sps)
        assertArrayEquals(byteArrayOf(0, 0, 0, 1, 104, 55), pps)
    }

    @Test fun fitsRotatedFramesAndKeepsVideoCornersInTheInputRange() {
        assertEquals(800 to 450, fitVideoSize(800, 600, 1920, 1080))
        val (width, height) = fitVideoSize(800, 600, 1080, 1920)!!
        assertEquals(338 to 600, width to height)
        assertEquals(0, normalizeCoordinate(0f, width))
        assertEquals(65535, normalizeCoordinate(width.toFloat(), width))
        assertEquals(65535, normalizeCoordinate(height.toFloat(), height))
        assertEquals(null, fitVideoSize(0, 0, 1920, 1080))
    }
}
