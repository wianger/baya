package dev.wianger.collie.feature.inbox

import dev.wianger.collie.core.CleanupPhase
import dev.wianger.collie.core.DeleteEnd
import dev.wianger.collie.core.Why

/** The words a delete's end is told in, each a template taking the host's name, then what is left. */
internal data class SeenToWords(
    val done: String,
    val left: String,
    val givenUp: String,
    val notDone: String,
    val unknown: String,
    val refused: String,
)

/** What to tell of a delete's end: [text], and whether the person may ask its shells be seen to again. */
internal data class Told(
    val text: String,
    val retry: Boolean,
)

/** How a delete from this device ended on [host], in [words]; [refusal], a refusal's own account. */
internal fun told(
    end: DeleteEnd,
    host: String,
    words: SeenToWords,
    refusal: (DeleteEnd.NotDeleted) -> String,
): Told =
    when (end) {
        is DeleteEnd.Shells ->
            when {
                end.phase == CleanupPhase.Settled && end.failed.isEmpty() ->
                    Told(
                        words.done.format(host),
                        retry = false,
                    )
                end.phase == CleanupPhase.Exhausted ->
                    Told(words.givenUp.format(host, end.failed.joinToString("\n")), retry = true)
                else -> Told(words.left.format(host, end.failed.joinToString("\n")), retry = false)
            }
        is DeleteEnd.NotDeleted ->
            Told(
                when (end.refused.why) {
                    Why.SessionLive -> words.notDone.format(host)
                    Why.NoSuchSession -> words.unknown.format(host)
                    else -> words.refused.format(refusal(end))
                },
                retry = false,
            )
    }
