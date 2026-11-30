package app.rill.viewer

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import java.io.IOException

class AppUpdatesTest {
    private fun release(tag: String, digest: String = "sha256:${"a".repeat(64)}") = JSONObject()
        .put("tag_name", tag)
        .put("assets", JSONArray().put(JSONObject()
            .put("name", "Rill-Android.apk").put("state", "uploaded")
            .put("id", 123456).put("size", 50_000).put("digest", digest)))

    @Test fun onlyOffersNewerReleaseVersions() {
        assertEquals(AndroidUpdate("0.10.0", 123456, 50_000, "a".repeat(64)),
            androidUpdate(release("v0.10.0"), "0.9.0"))
        assertNull(androidUpdate(release("v0.2.1"), "0.2.1"))
        assertNull(androidUpdate(release("v0.2.1"), "0.3.0"))
    }

    @Test(expected = IOException::class)
    fun requiresPublishedChecksum() {
        androidUpdate(release("v0.2.2", "unknown"), "0.2.1")
    }
}
