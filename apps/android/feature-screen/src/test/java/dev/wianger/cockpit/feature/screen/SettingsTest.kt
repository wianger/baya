package dev.wianger.cockpit.feature.screen

import dev.wianger.cockpit.core.Path
import dev.wianger.cockpit.moonlight.StreamSettings
import org.junit.Assert.assertEquals
import org.junit.Test

class SettingsTest {
    @Test
    fun aDirectPathGetsAllThePhoneShows() {
        assertEquals(StreamSettings(2424, 1080, 60, 20_000), settingsFor(Path.Direct, 2424, 1080))
    }

    @Test
    fun aRelayOrAnUnknownPathGetsFewerFramesAndBits() {
        for (path in listOf(Path.Relayed("fra"), null)) {
            assertEquals(StreamSettings(2424, 1080, 30, 4_000), settingsFor(path, 2424, 1080))
        }
    }
}
