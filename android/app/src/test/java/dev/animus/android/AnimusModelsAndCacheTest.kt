package dev.animus.android

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.nio.file.Files

class AnimusModelsAndCacheTest {
    @Test
    fun failedFastEntryCannotStarveOtherCandidates() {
        val health = EntryHealth()
        val ids = listOf("a", "b")
        health.success("a", 100)
        health.success("b", 25)
        assertEquals("b", health.choose(ids, 0))
        health.failed("b", 1)
        assertEquals("a", health.choose(ids, 2))
        health.failed("a", 3)
        assertEquals(null, health.choose(ids, 4))
        assertEquals("b", health.choose(ids, 60_001))
    }

    @Test
    fun automaticEntryChangesNeverReplaceAnOpenConversation() {
        val state = AnimusUiState(characters = listOf(CharacterItem("c", "C", "", "")))
        assertTrue(state.canFailOver())
        assertFalse(state.copy(route = ScreenRoute.Chat("c")).canFailOver())
        assertFalse(state.copy(route = ScreenRoute.GroupChat("g")).canFailOver())
        assertFalse(state.copy(isStreaming = true).canFailOver())
        assertFalse(state.copy(hostOnline = true).canFailOver())
        assertFalse(state.copy(characters = emptyList()).canFailOver())
    }

    @Test
    fun groupRecoveryUsesConfirmedCursorAndKeepsNewestMetadata() = kotlinx.coroutines.runBlocking {
        val requests = mutableListOf<String>()
        val result = catchUpGroup("g", "2") { cursor ->
            requests.add(cursor)
            val ids = when (cursor) {
                "" -> 5..6
                "5" -> 3..5
                "3" -> 1..2
                else -> error("read past checkpoint")
            }
            PhoneChatDetail(
                "g", "page$cursor", emptyList(), null, false, false, NotifyPolicy.NORMAL,
                ids.map { PhoneTimelineItem("message", it.toString(), it.toLong()) }, true,
            )
        }
        assertEquals(listOf("", "5", "3"), requests)
        assertEquals("page", result.name)
        assertEquals((1..6).map { it.toString() }, result.timeline.map { it.eventId })
    }

    @Test(expected = IllegalStateException::class)
    fun stalledGroupCursorCannotAdvanceReadReceipt() {
        kotlinx.coroutines.runBlocking {
            catchUpGroup("g", "missing") {
                PhoneChatDetail(
                    "g", null, emptyList(), null, false, false, NotifyPolicy.NORMAL,
                    listOf(PhoneTimelineItem("message", "same", 1)), true,
                )
            }
        }
    }

    @Test
    fun partialConnectionAndLostUpdateStreamAreRetried() {
        val state = AnimusUiState(irohReady = true, hosts = listOf(PairedHost("a", "A")), hostOnline = true)
        assertFalse(state.needsRecovery())
        assertTrue(state.copy(characterListFailed = true).needsRecovery())
        assertTrue(state.copy(hostOnline = false, loading = true).needsRecovery())
        assertFalse(state.copy(hostOnline = false, hosts = emptyList()).needsRecovery())
    }

    @Test
    fun retryAcknowledgementKeepsNewerAttachmentOnlyMessage() {
        val dir = Files.createTempDirectory("outbox").toFile()
        try {
            val cache = ChatCache(dir, Aes256GcmCipher(ByteArray(32)))
            val old = PendingGroupMessage("old", "group", "first", 1)
            val next = PendingGroupMessage("new", "group", "", 2, """[{"filename":"a.jpg"}]""")
            cache.savePendingGroupMessages("host", listOf(old, next))
            cache.acknowledgeGroupMessage("host", old.id)
            cache.clearAll()
            assertEquals(listOf(next), cache.loadPendingGroupMessages("host"))
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun returningToChatKeepsLiveReplyAndOnlyOneCopyOfInput() {
        val input = ChatMessage("local-1", "user", "hello")
        val reply = ChatMessage("reply-1", "assistant", "partial", isStreaming = true)
        val turn = listOf(input, reply)
        assertEquals(turn, (turn + reply).withLiveTurn(turn))
        assertEquals(turn, emptyList<ChatMessage>().withLiveTurn(turn))
    }

    @Test
    fun completedReplySurvivesRestartBeforeHistoryRefresh() {
        val dir = Files.createTempDirectory("chat").toFile()
        try {
            val cipher = Aes256GcmCipher(ByteArray(32))
            val turn = listOf(ChatMessage("local-1", "user", "hello"), ChatMessage("reply-1", "assistant", "hi"))
            ChatCache(dir, cipher).saveStream("host", "alice", turn, false)
            assertEquals(turn, ChatCache(dir, cipher).loadStream("host", "alice")?.messages)
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun steeringKeepsPartialReplyAndRepeatedIdenticalInputsDistinct() {
        val reply = ChatMessage("reply-1", "assistant", "first", isStreaming = true)
        val a = ChatMessage("local-a", "user", "more")
        val b = a.copy(id = "local-b")
        val next = reply.copy(content = "second")
        val updated = listOf(reply, a, b).updateReply(next)
        assertEquals(listOf(next, a, b), updated)
        val injected = updated.injectInput(a, next)
        assertEquals(listOf("second", "more", "", "more"), injected.map { it.content })
        assertEquals(1, injected.count { it.isStreaming })
        assertEquals(4, injected.distinctBy { it.id }.size)
    }

    @Test
    fun switchingHostDropsPreviousSnapshotButKeepsLocalEndpoint() {
        val old = AnimusUiState(
            localEndpointId = "phone", irohReady = true, activeHostId = "pc",
            canCreateCharacter = true, characterListFailed = true,
            hostOnline = true, remoteDeviceId = "pc", loading = true,
            route = ScreenRoute.Chat("dragon"), isStreaming = true,
            characters = listOf(CharacterItem("dragon", "Dragon", "model", "prompt")),
        )
        val next = old.switchHost("vps", emptyList())
        assertEquals("vps", next.activeHostId)
        assertEquals("phone", next.localEndpointId)
        assertTrue(next.irohReady)
        assertTrue(next.characters.isEmpty())
        assertFalse(next.canCreateCharacter || next.characterListFailed)
        assertFalse(next.hostOnline || next.loading || next.isStreaming)
        assertEquals(ScreenRoute.CharacterList, next.route)
    }

    @Test
    fun modelsHandleCharacterUuidExperienceKindObserveAndUnknownSpeaker() {
        val observeChar = CharacterItem(
            characterId = "cloudra",
            characterUuid = "01950000-0000-7000-8000-000000000001",
            ownerUserId = "u1:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            accessRole = CharacterAccessRole.parse("observe"),
            displayName = "Cloudra",
            model = "gpt-5.2",
            baseInstructions = "Be direct.",
        )
        assertFalse(observeChar.canSendMessage())

        val chatChar = observeChar.copy(accessRole = CharacterAccessRole.parse("chat"))
        assertTrue(chatChar.canSendMessage())

        val direct = ExperienceKind.parse(
            JSONObject().put("kind", "direct").put("peer_user_id", "u1:alice")
        )
        assertEquals(ExperienceKind.Direct("u1:alice"), direct)
        val group = ExperienceKind.parse(JSONObject().put("kind", "group"))
        assertEquals(ExperienceKind.Group, group)

        val legacyMsg = ChatMessage(
            id = "ev-1",
            role = "user",
            content = "legacy message",
            speakerUserId = null,
        )
        assertEquals("历史身份未知", legacyMsg.speakerLabel())
    }

    @Test
    fun encryptedChatCacheSeparatesExperiencesAndStoresZeroPlaintextOnDisk() {
        val tempDir = Files.createTempDirectory("animus-android-cache-test").toFile()
        try {
            val key32 = ByteArray(32) { (it + 7).toByte() }
            val cache = ChatCache(tempDir, Aes256GcmCipher(key32))
            val hostId = "host-ep-1"
            val charUuid = "01950000-0000-7000-8000-000000000002"
            val expA = "01950000-0000-7000-8000-00000000000a"
            val expB = "01950000-0000-7000-8000-00000000000b"

            val secretA = "SUPER_SECRET_ALICE_PRIVATE_CHAT"
            val secretB = "GROUP_COLLAB_MESSAGE_BOB"

            cache.saveStream(
                hostId = hostId,
                characterUuid = charUuid,
                experienceId = expA,
                messages = listOf(
                    ChatMessage(
                        id = "m-a1",
                        role = "user",
                        content = secretA,
                        speakerUserId = "u1:alice",
                        experienceId = expA,
                    )
                ),
                hasMore = false,
            )
            cache.saveStream(
                hostId = hostId,
                characterUuid = charUuid,
                experienceId = expB,
                messages = listOf(
                    ChatMessage(
                        id = "m-b1",
                        role = "user",
                        content = secretB,
                        speakerUserId = "u1:bob",
                        experienceId = expB,
                    )
                ),
                hasMore = true,
            )

            // Verify raw files on disk contain zero plaintext.
            val files = tempDir.listFiles().orEmpty()
            assertTrue(files.size >= 2)
            for (f: File in files) {
                val raw = String(f.readBytes(), Charsets.ISO_8859_1)
                assertFalse("plaintext leaked into ${f.name}", raw.contains(secretA))
                assertFalse("plaintext leaked into ${f.name}", raw.contains(secretB))
            }

            // Verify strict isolation between (characterUuid, expA) and (characterUuid, expB).
            val loadedA = cache.loadStream(hostId, charUuid, expA)
            val loadedB = cache.loadStream(hostId, charUuid, expB)
            assertNotNull(loadedA)
            assertNotNull(loadedB)
            assertEquals(1, loadedA!!.messages.size)
            assertEquals(secretA, loadedA.messages[0].content)
            assertEquals("u1:alice", loadedA.messages[0].speakerUserId)
            assertEquals(1, loadedB!!.messages.size)
            assertEquals(secretB, loadedB.messages[0].content)
            assertTrue(loadedB.hasMore)
        } finally {
            tempDir.deleteRecursively()
        }
    }
}
