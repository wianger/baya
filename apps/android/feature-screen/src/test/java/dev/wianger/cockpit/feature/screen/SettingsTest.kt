package dev.wianger.cockpit.feature.screen

import dev.wianger.cockpit.moonlight.StreamSettings
import org.junit.Assert.assertEquals
import org.junit.Test

class SettingsTest {
    @Test
    fun theStreamIsAllThePhoneShows() {
        assertEquals(StreamSettings(2424, 1080, 60, 20_000), settingsFor(2424, 1080))
    }
}
