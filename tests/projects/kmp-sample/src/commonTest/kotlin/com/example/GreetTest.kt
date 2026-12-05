package com.example

import kotlin.test.Test
import kotlin.test.assertEquals

class GreetTest {

    @Test
    fun `greet with default name`() {
        assertEquals("Hello, World!", greet())
    }

    @Test
    fun `greet with custom name`() {
        assertEquals("Hello, Kargo!", greet("Kargo"))
    }
}
