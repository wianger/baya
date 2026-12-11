package dev.wianger.collie.feature.screen

import dev.wianger.collie.moonlight.StreamSettings
import org.junit.Assert.assertEquals
import org.junit.Test

class SettingsTest {
    @Test
    fun theHostsScreenFillsWhatThePhoneShowsAtItsOwnShape() {
        // A 16:9 laptop on a 20:9 phone: as tall as the phone.
        assertEquals(StreamSettings(1920, 1080, 60, 20_000), settingsFor(2424, 1080, 2560, 1440))
        // A wider screen: as wide as the phone, sides even.
        assertEquals(StreamSettings(2424, 1014, 60, 20_000), settingsFor(2424, 1080, 3440, 1440))
    }

    @Test
    fun aSmallScreenIsNeverBlownUp() {
        assertEquals(StreamSettings(1280, 720, 60, 20_000), settingsFor(2424, 1080, 1280, 720))
    }
}
