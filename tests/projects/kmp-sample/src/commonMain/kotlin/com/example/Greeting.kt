package com.example

internal fun salutation(): String = "Hello"

fun greet(name: String = "World"): String = "${salutation()}, $name!"
