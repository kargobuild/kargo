package com.example

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

class PlatformTest {

    @Test
    fun `platform names the jvm`() {
        assertTrue(platform().endsWith("from JVM"), platform())
    }

    @Test
    fun `the declared source root is on the test classpath too`() {
        assertEquals("Hello from a declared source root", relocated())
    }

    @Test
    fun `a jvm test sees the shared source set`() {
        assertEquals("Hello, jvmTest!", greet("jvmTest"))
    }
}
