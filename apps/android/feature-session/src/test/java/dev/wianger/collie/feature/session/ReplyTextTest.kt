package dev.wianger.collie.feature.session

import dev.wianger.collie.core.Block
import org.junit.Assert.assertEquals
import org.junit.Test

class ReplyTextTest {
    @Test
    fun aReplyIsItsTextBlocksAsWritten() {
        val blocks =
            listOf(
                Block.Thinking("not this"),
                Block.Text("# Done\n\n- **one**\n"),
                Block.Text("\nsee `x`"),
            )
        assertEquals("# Done\n\n- **one**\n\nsee `x`", replyText(blocks))
        assertEquals("", replyText(listOf(Block.Thinking("only thought"))))
    }
}
