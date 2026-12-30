package com.zanshin.desk

import java.io.File
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okio.Buffer
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class AvatarCacheTest {
    @get:Rule
    val temp = TemporaryFolder()

    private lateinit var server: MockWebServer
    private lateinit var cacheDir: File

    @Before
    fun setUp() {
        server = MockWebServer()
        server.start()
        cacheDir = temp.newFolder("avatars")
    }

    @After
    fun tearDown() {
        server.shutdown()
    }

    @Test
    fun policy_acceptsOnlyHttpsAvatarUrls() {
        assertTrue(AvatarPolicy.isSupportedUrl("https://avatars.githubusercontent.com/u/987654321?v=4"))
        assertTrue(AvatarPolicy.isSupportedUrl("https://avatars.yandex.net/get-yapic/1/islands-200"))
        assertFalse(AvatarPolicy.isSupportedUrl(null))
        assertFalse(AvatarPolicy.isSupportedUrl(""))
        assertFalse(AvatarPolicy.isSupportedUrl("http://avatars.githubusercontent.com/u/1"))
        assertFalse(AvatarPolicy.isSupportedUrl("javascript:alert(1)"))
        assertFalse(AvatarPolicy.isSupportedUrl("file:///etc/passwd"))
        assertFalse(AvatarPolicy.isSupportedUrl("https:///nohost"))
        assertFalse(AvatarPolicy.isSupportedUrl("https://example.com/a b.png"))
        assertFalse(AvatarPolicy.isSupportedUrl("https://example.com/\u0000x"))
        assertFalse(AvatarPolicy.isSupportedUrl("https://" + "a".repeat(3000)))
    }

    @Test
    fun cacheKey_isStableSha256AndDiffersPerUrl() {
        val a = AvatarPolicy.cacheKey("https://avatars.githubusercontent.com/u/1")
        val b = AvatarPolicy.cacheKey("https://avatars.githubusercontent.com/u/2")

        assertEquals(64, a.length)
        assertTrue(a.all { it in '0'..'9' || it in 'a'..'f' })
        assertEquals(a, AvatarPolicy.cacheKey("  https://avatars.githubusercontent.com/u/1  "))
        assertNotEquals(a, b)
    }

    @Test
    fun imageSignature_recognizesCommonFormatsAndRejectsHtml() {
        assertTrue(AvatarPolicy.looksLikeImage(PNG_BYTES))
        assertTrue(AvatarPolicy.looksLikeImage(JPEG_BYTES))
        assertTrue(AvatarPolicy.looksLikeImage(GIF_BYTES))
        assertTrue(AvatarPolicy.looksLikeImage(WEBP_BYTES))
        assertFalse(AvatarPolicy.looksLikeImage("<html><body>error</body></html>".toByteArray()))
        assertFalse(AvatarPolicy.looksLikeImage(ByteArray(0)))
        assertFalse(AvatarPolicy.looksLikeImage(ByteArray(8)))
    }

    @Test
    fun fetch_downloadsImageOnce_thenServesFromDiskCache() {
        val url = server.url("/avatar.png").toString()
        server.enqueue(imageResponse(PNG_BYTES))
        val cache = testCache(urlValidator = { true })

        val first = cache.fetch(url)
        val second = cache.fetch(url)

        assertArrayEquals(PNG_BYTES, first)
        assertArrayEquals(PNG_BYTES, second)
        assertEquals("second call must not hit the network", 1, server.requestCount)
        assertEquals(1, cacheDir.listFiles()!!.size)
        val recorded = server.takeRequest()
        assertEquals("image/*", recorded?.getHeader("Accept"))
        assertTrue(recorded?.getHeader("User-Agent")?.startsWith("ZanshinDesk-Android/") == true)
    }

    @Test
    fun fetch_returnsNullOnHttpErrorHtmlOrOversizedResponse_withoutCaching() {
        val cache = testCache(urlValidator = { true }, maxBytes = 32)

        val notFound = server.url("/404").toString()
        server.enqueue(MockResponse().setResponseCode(404).setBody("nope"))
        assertNull(cache.fetch(notFound))

        val html = server.url("/html").toString()
        server.enqueue(
            MockResponse().setResponseCode(200)
                .setHeader("Content-Type", "text/html")
                .setBody("<html>login</html>")
        )
        assertNull(cache.fetch(html))

        // 200 с типом image/png, но HTML внутри — сигнатура не совпадает.
        val fakeImage = server.url("/fake.png").toString()
        server.enqueue(
            MockResponse().setResponseCode(200)
                .setHeader("Content-Type", "image/png")
                .setBody("<html>not an image at all</html>")
        )
        assertNull(cache.fetch(fakeImage))

        // Ответ больше лимита отклоняется, даже если это настоящая картинка.
        val big = server.url("/big.png").toString()
        server.enqueue(imageResponse(ByteArray(64) { PNG_BYTES[it % PNG_BYTES.size] }))
        assertNull(cache.fetch(big))
        assertEquals(0, cacheDir.listFiles()!!.size)
    }

    @Test
    fun fetch_rejectsUnsupportedUrlWithoutNetwork() {
        val cache = AvatarHttpCache(cacheDir, OkHttpClient())
        assertNull(cache.fetch("http://avatars.githubusercontent.com/u/1"))
        assertNull(cache.fetch("not a url"))
        assertEquals(0, server.requestCount)
    }

    @Test
    fun fetch_replacesCorruptedCacheEntryWithFreshDownload() {
        val url = server.url("/avatar.png").toString()
        val cache = testCache(urlValidator = { true })
        val cacheFile = File(cacheDir, AvatarPolicy.cacheKey(url))
        cacheFile.writeBytes("<html>corrupted</html>".toByteArray())
        server.enqueue(imageResponse(PNG_BYTES))

        val bytes = cache.fetch(url)

        assertArrayEquals(PNG_BYTES, bytes)
        assertEquals(1, server.requestCount)
        assertArrayEquals(PNG_BYTES, cacheFile.readBytes())
    }

    @Test
    fun fetch_networkFailureReturnsNullAndDoesNotCreateCacheFile() {
        val url = server.url("/avatar.png").toString()
        server.shutdown()
        val cache = AvatarHttpCache(
            dir = cacheDir,
            client = OkHttpClient.Builder().build(),
            urlValidator = { true }
        )

        val bytes = cache.fetch(url)

        assertNull(bytes)
        assertEquals(0, cacheDir.listFiles()!!.size)
    }

    private fun testCache(
        urlValidator: (String?) -> Boolean,
        maxBytes: Int = AvatarPolicy.MAX_AVATAR_BYTES
    ) = AvatarHttpCache(cacheDir, urlValidator = urlValidator, maxBytes = maxBytes)

    private fun imageResponse(bytes: ByteArray): MockResponse {
        val buffer = Buffer().write(bytes)
        return MockResponse().setResponseCode(200)
            .setHeader("Content-Type", "image/png")
            .setBody(buffer)
    }

    private companion object {
        val PNG_BYTES = byteArrayOf(
            0x89.toByte(), 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A,
            0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52
        )
        val JPEG_BYTES = byteArrayOf(
            0xFF.toByte(), 0xD8.toByte(), 0xFF.toByte(), 0xE0.toByte(),
            0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00
        )
        val GIF_BYTES = "GIF89a0123456789".toByteArray()
        val WEBP_BYTES = "RIFF\u0000\u0000\u0000\u0000WEBPVP8 ".toByteArray()
    }
}
