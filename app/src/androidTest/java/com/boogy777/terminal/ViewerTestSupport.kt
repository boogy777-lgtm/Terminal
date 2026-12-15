package com.boogy777.terminal

import androidx.compose.ui.test.junit4.AndroidComposeTestRule
import androidx.lifecycle.ViewModelProvider

internal fun AndroidComposeTestRule<*, MainActivity>.awaitSession(): TerminalSession {
    val model = runOnIdle { ViewModelProvider(activity)[TerminalViewModel::class.java] }
    waitUntil(timeoutMillis = 15_000) { model.session.value != null }
    return requireNotNull(model.session.value)
}
