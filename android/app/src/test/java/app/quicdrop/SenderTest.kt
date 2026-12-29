package app.quicdrop

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SenderTest {
    @Test
    fun onlyContentUrisAreShareable() {
        assertTrue(isShareable("content"))
        assertFalse(isShareable("file"))
        assertFalse(isShareable("android.resource"))
        assertFalse(isShareable(null))
    }

    @Test
    fun fileNamesCannotLeaveTheStagingFolder() {
        val cases = mapOf(
            "../../shared_prefs/prefs.xml" to "shared_prefsprefs.xml",
            "..\\..\\evil" to "evil",
            "..." to "file",
            "" to "file",
            "a\u0000b\nc" to "abc",
            "report <final>?.pdf" to "report final.pdf",
            "photo.jpg" to "photo.jpg",
        )
        for ((raw, expected) in cases) assertEquals(raw, expected, safeFileName(raw, "file"))
    }
}
