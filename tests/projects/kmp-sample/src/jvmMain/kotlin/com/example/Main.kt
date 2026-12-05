package com.example

fun platform(): String = "${salutation()} from JVM"

fun main() {
    println(greet("kmp-sample"))
    println(platform())
    println(relocated())
}
