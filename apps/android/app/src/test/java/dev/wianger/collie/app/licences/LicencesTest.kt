package dev.wianger.collie.app.licences

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

// org.json is Android's: the parsers run under Robolectric.
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36])
class LicencesTest {
    @Test
    fun rustCratesShareTheTextsTheyShip() {
        val texts = Texts()
        texts.add("earlier text")
        val json =
            """
            {"crates":[
              {"name":"a","version":"1.0.0","license":"MIT","repository":"https://a","texts":[0,1]},
              {"name":"b","version":"2.0.0","license":null,"repository":null,"texts":[1]},
              {"name":"c","version":"3.0.0","license":"MPL-2.0","repository":"https://c","texts":[]}
            ],"texts":["MIT text","Apache text"]}
            """.trimIndent()
        val (a, b, c) = rustNotices(json, texts)
        assertEquals(Notice("a", "1.0.0", "MIT", "https://a", listOf(1, 2)), a)
        assertEquals(Notice("b", "2.0.0", null, null, listOf(2)), b)
        assertEquals(emptyList<Int>(), c.texts)
        assertEquals(listOf("earlier text", "MIT text", "Apache text"), texts.toList())
    }

    @Test
    fun jvmLibrariesNameTheirLicencesAndShareTheirTexts() {
        val texts = Texts()
        val json =
            """
            {"libraries":[
              {"uniqueId":"x:a","name":"A","artifactVersion":"1.0","licenses":["Apache-2.0"],"website":"https://a"},
              {"uniqueId":"x:b","artifactVersion":"2.0","licenses":["Apache-2.0","lgpl"],"scm":{"url":"https://b"}},
              {"uniqueId":"x:c","name":"C","licenses":[]}
            ],"licenses":{
              "Apache-2.0":{"name":"Apache License 2.0","spdxId":"Apache-2.0","content":"Apache text"},
              "lgpl":{"name":"GNU LGPL","content":"LGPL text"}
            }}
            """.trimIndent()
        val (a, b, c) = jvmNotices(json, texts)
        assertEquals(Notice("A", "1.0", "Apache-2.0", "https://a", listOf(0)), a)
        // No name: its id; a licence without an SPDX id: its name; no website: its repository.
        assertEquals(Notice("x:b", "2.0", "Apache-2.0 AND GNU LGPL", "https://b", listOf(0, 1)), b)
        assertEquals(Notice("C", null, null, null, emptyList()), c)
    }

    @Test
    fun wrappedLinesJoinAndListItemsStay() {
        val text =
            """
                Copyright 2001 Xiph.Org, Skype Limited,
                               Jean-Marc Valin

            Redistribution and use are permitted provided that the
            following conditions are met:

            - Redistributions of source code must retain the
            above copyright notice.
            - Redistributions in binary form must reproduce it.
            (a) one
            1. two
            Inc. is no item
            """.trimIndent()
        assertEquals(
            listOf(
                "Copyright 2001 Xiph.Org, Skype Limited, Jean-Marc Valin",
                "Redistribution and use are permitted provided that the following conditions are met:",
                "- Redistributions of source code must retain the above copyright notice.\n" +
                    "- Redistributions in binary form must reproduce it.\n(a) one\n1. two Inc. is no item",
            ),
            reflow(text),
        )
    }

    @Test
    fun theAppCarriesEveryListAndText() {
        val licences = loadLicences(RuntimeEnvironment.getApplication())
        for (origin in Origin.entries) {
            assertTrue("$origin is empty", licences.sections.getValue(origin).isNotEmpty())
        }
        val all = licences.sections.values.flatten()
        // Each states its terms or carries their text.
        for (notice in all) {
            assertTrue("${notice.name} says nothing", notice.license != null || notice.texts.isNotEmpty())
        }
        val names = all.map { it.name }
        for (expected in listOf("moonlight-common-c", "Opus", "tokio", "Activity", "Lucide")) {
            assertTrue("$expected is listed", expected in names)
        }
        assertTrue(licences.texts[licences.own[0]].startsWith("GNU GENERAL PUBLIC LICENSE"))
        assertTrue(licences.texts[licences.own[1]].contains("Moonlight"))
    }
}
