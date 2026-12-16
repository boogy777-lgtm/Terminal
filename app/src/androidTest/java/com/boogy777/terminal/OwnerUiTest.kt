package com.boogy777.terminal

import android.os.Bundle
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.filters.SdkSuppress
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.runBlocking
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.OwnerFeedV1
import uniffi.terminal_ffi.decodeSnapshotV1
import uniffi.terminal_ffi.encodeSnapshotV1
import java.io.Closeable
import java.io.IOException
import java.net.InetAddress
import java.net.ServerSocket
import java.util.UUID
import kotlin.concurrent.thread

// AT-39. Default: isolated loopback fixture. TESTS/acceptance/android_owner.py
// runs the same UI path against two consecutive real SQLite daemon processes.
@RunWith(AndroidJUnit4::class)
@SdkSuppress(minSdkVersion = 24)
class OwnerUiTest {
    @get:Rule val ui = createAndroidComposeRule<MainActivity>()
    private val instrumentation = InstrumentationRegistry.getInstrumentation()

    private fun await(text: String) {
        ui.waitUntil(15_000) {
            ui.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty()
        }
    }

    private fun withOwnerSession(test: ((String) -> Unit) -> Unit) {
        val args = InstrumentationRegistry.getArguments()
        val host = args.getString("ownerPort")
        val token = args.getString("ownerToken") ?: UUID.randomUUID().toString()
        val fixture = if (host == null) Peer(token) else null
        val model = ui.awaitSession()
        val initial = model.page
        try {
            ui.onNode(hasText("Ещё") and isSelectable()).performClick()
            ui.onNodeWithText("Снимок сервера", useUnmergedTree = true).performScrollTo().performClick()
            val fields = ui.onAllNodes(hasSetTextAction())
            fields[0].performTextReplacement(host ?: fixture!!.port.toString())
            fields[1].performTextReplacement(token)
            ui.onNodeWithText("Подключить").performClick()
            test { name ->
                if (fixture != null) fixture.stage = name
                else instrumentation.sendStatus(2, Bundle().apply { putString("owner_stage", name) })
            }
            ui.onNodeWithText("Закрыть").performClick()
            ui.runOnIdle { assertNull(model.owner) }
        } finally {
            fixture?.close()
            ui.runOnIdle {
                model.disconnectOwner()
                model.navigate(initial)
            }
        }
    }

    @Test
    fun disconnectKeepsStaleSnapshotUntilFullResync() = withOwnerSession { stage ->
        await("Ревизия 1 · Событие 260")
        ui.onNodeWithText("Закрытие: 86,7090").assertExists()
        ui.onNodeWithText("EMA 21 · 85,8588").assertExists()
        stage("disconnect")
        await("Нет связи. Снимок устарел.")
        ui.onNodeWithText("Ревизия 1 · Событие 260").assertExists()
        stage("resume")
        await("Ревизия 2 · Событие 261")
        ui.onNodeWithText("EMA 9 ·", substring = true).assertDoesNotExist()
        ui.onNodeWithText("EMA 233 ·", substring = true).assertExists()
    }

    @Test
    fun retainsLastSnapshotUntilCompatibleServerReturns() = withOwnerSession { stage ->
        val incompatible = "Несовместимая версия API. Требуется v1."
        val stale = "Снимок устарел. Возраст: "
        fun assertLastSnapshot() {
            ui.onNodeWithText("Ревизия 1 · Событие 260").assertExists()
            ui.onNodeWithText("Закрытие: 86,7090").assertExists()
            ui.onNodeWithText("EMA 21 · 85,8588").assertExists()
        }

        await("Сервер на связи")
        assertLastSnapshot()
        stage("version")
        await(incompatible)
        assertLastSnapshot()
        ui.onNodeWithText("Нет связи.", substring = true).assertDoesNotExist()
        ui.onNodeWithText("Доступ отклонён.", substring = true).assertDoesNotExist()
        ui.onNodeWithText("Повреждённый снимок.").assertDoesNotExist()

        // A collection remembers the node IDs from its first query. Resolve the
        // current caption again after the flow publishes another stale snapshot.
        fun ageSeconds() = ui.onAllNodesWithText(stale, substring = true)
            .fetchSemanticsNodes().singleOrNull()
            ?.config?.get(SemanticsProperties.Text)?.singleOrNull()?.text
            ?.removePrefix(stale)?.removeSuffix(" с")?.toLongOrNull()
        val firstAge = checkNotNull(ageSeconds())
        ui.waitUntil(15_000) { ageSeconds()?.let { it > firstAge } == true }
        ui.onNodeWithText(incompatible).assertExists()
        assertLastSnapshot()

        stage("compatible")
        await("Снимок синхронизирован")
        ui.onNodeWithText(incompatible).assertDoesNotExist()
        ui.onNodeWithText(stale, substring = true).assertDoesNotExist()
        assertLastSnapshot()
        await("Сервер на связи")
    }

    @Test
    fun refusesBadCredentialsRedirectOversizeAndUnknownVersion() {
        val token = UUID.randomUUID().toString()
        Peer(token).use { peer ->
            val client = OwnerClient(peer.port, token)
            OwnerFeedV1().use { feed ->
                val reader = OwnerFeedReader()
                assertThrows(AccessDenied::class.java) {
                    runBlocking { OwnerClient(peer.port, token.reversed()).fetch(feed, reader) }
                }
                for (stage in listOf("redirect", "oversize")) {
                    peer.stage = stage
                    assertThrows(InvalidPublication::class.java) {
                        runBlocking { client.fetch(feed, reader) }
                    }
                }
                peer.stage = "version"
                assertThrows(uniffi.terminal_ffi.SnapshotV1Exception.UnsupportedVersion::class.java) {
                    runBlocking { client.fetch(feed, reader) }
                }
            }
        }
    }

    @Test
    fun ownerClientUsesFeedForAlertsAndDropsMismatchedPages() {
        val token = UUID.randomUUID().toString()
        Peer(token).use { peer ->
            OwnerFeedV1().use { feed ->
                val client = OwnerClient(peer.port, token)
                val reader = OwnerFeedReader()
                peer.stage = "alerts"
                assertNotNull(runBlocking { client.fetch(feed, reader) }.alerts)
                peer.stage = "alerts-stale"
                assertNull(runBlocking { client.fetch(feed, reader) }.alerts)
                peer.stage = "alerts-denied"
                assertThrows(AccessDenied::class.java) {
                    runBlocking { client.fetch(feed, reader) }
                }
            }
        }
    }

    private class Peer(private val token: String) : Closeable {
        private val server = ServerSocket(0, 4, InetAddress.getByName("127.0.0.1"))
        val port = server.localPort
        @Volatile var stage = "initial"
        private val demo = InstrumentationRegistry.getInstrumentation().context.assets
            .open("daemon-demo.json").use { it.readBytes() }
        private val previous = decodeSnapshotV1(demo)
        private val next = encodeSnapshotV1(previous.copy(
            seq = 261uL, configRevision = 2uL,
            ema = previous.ema.filter { it.period == 21 || it.period == 50 } +
                previous.ema.first().copy(period = 233),
        ))
        private val worker = thread(isDaemon = true) {
            while (!server.isClosed) {
                try {
                    server.accept().use { socket ->
                        socket.soTimeout = 2_000
                        val reader = socket.getInputStream().bufferedReader()
                        val request = reader.readLine()
                        val headers = generateSequence { reader.readLine() }.takeWhile { it.isNotEmpty() }.toList()
                        val state = stage
                        val isAlert = request == "GET /v1/alerts HTTP/1.1"
                        val code = when {
                            "Authorization: Bearer $token" !in headers -> 401
                            isAlert && state == "alerts-denied" -> 403
                            isAlert && state.startsWith("alerts") -> 200
                            request != "GET /v1/snapshot HTTP/1.1" -> 404
                            state == "disconnect" -> 503
                            state == "redirect" -> 302
                            else -> 200
                        }
                        val body = if (isAlert) {
                            val id = if (state == "alerts-stale") "different"
                                else JSONObject(demo.decodeToString()).getString("snapshot_id")
                            """{"version":1,"snapshot_id":"$id","more":false,"alerts":[]}""".toByteArray()
                        } else when (state) {
                            "resume" -> next
                            "version" -> demo.decodeToString().replace("\"version\":1", "\"version\":2").toByteArray()
                            "oversize" -> ByteArray(65_537)
                            else -> demo // Both "initial" and "compatible" use the same v1 snapshot.
                        }
                        val link = if (!isAlert && state.startsWith("alerts")) {
                            "Link: </v1/alerts>; rel=\"alerts\"\r\n"
                        } else ""
                        val head = "HTTP/1.1 $code Test\r\nContent-Type: application/json\r\n" +
                            "Content-Length: ${body.size}\r\nConnection: close\r\nLocation: /other\r\n$link\r\n"
                        socket.getOutputStream().apply { write(head.toByteArray()); write(body) }
                    }
                } catch (_: IOException) {
                    // Closing a peer or rejecting the response early can interrupt socket I/O.
                }
            }
        }
        override fun close() {
            server.close()
            worker.join(3_000)
            assertFalse(worker.isAlive)
        }
    }
}
