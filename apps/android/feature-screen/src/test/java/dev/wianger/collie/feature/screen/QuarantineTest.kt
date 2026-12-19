package dev.wianger.collie.feature.screen

import dev.wianger.collie.moonlight.Busy
import dev.wianger.collie.moonlight.Quarantined
import org.junit.Assert.assertEquals
import org.junit.Test

/** A phone whose last stream could not end shows the restart it needs, not a failure to retry. */
class QuarantineTest {
    @Test
    fun aQuarantineShowsItsOwnStateAndOtherFailuresStayStopped() {
        assertEquals(Desktop.Quarantined, Quarantined("the decoder did not let go").shown())
        assertEquals(Desktop.Stopped(Why.Busy), Busy().shown())
        assertEquals(Desktop.Stopped(Why.Failed("odd")), IllegalStateException("odd").shown())
    }
}
