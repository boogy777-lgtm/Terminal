package com.boogy777.terminal

import java.time.LocalDate
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

class PositionDataTest {
    private val day = LocalDate.parse("2026-01-09")
    // Same fields as the public MOEX Si example, deliberately reordered.
    private val columns = listOf(
        "pos_short_num", "ticker", "sess_id", "trade_session_date", "clgroup", "pos_long",
        "seqnum", "tradetime", "pos_short", "tradedate", "systime", "pos", "pos_long_num",
    )
    private val row = """[108,"Si",7475,null,"YUR",3282087,58,"23:50:00",-4583365,"2026-01-09","2026-01-09 23:50:09",-1301278,395]"""
    private fun page(rows: String = row, dates: String = """[["2020-01-03","2026-01-09"]]""") =
        """{"futoi":{"columns":[${columns.joinToString(",") { "\"$it\"" }}],"data":[$rows]},"futoi.dates":{"columns":["from","till"],"data":$dates}}"""
    private fun parse(json: String) = parsePositions(json, "Si", day, 123L)
    private fun rejects(json: String) {
        assertThrows(Exception::class.java) { parse(json) }
    }

    @Test
    fun bindsOnlyObservedRfudFamiliesWithExactCaseAndExpiry() {
        fun future(ticker: String) = Instrument(ticker, "", InstrumentKind.FUTURE).positionFamily?.code
        assertEquals("Si", future("SiZ6"))
        assertEquals("RI", future("RIH7"))
        assertEquals("SR", future("SRZ6"))
        assertEquals("SBERF", future("SBERF"))
        assertEquals("Eu", future("EuM7"))
        assertEquals("W4", future("W4M7"))
        listOf("Si", "RI", "SIZ6", "siZ6", "SiI6", "SiZ26", "UNKNOWN", "SBERFZ6", "XXZ6").forEach {
            assertNull(future(it))
        }
        assertNull(Instrument("SiZ6", "", InstrumentKind.COMMON).positionFamily)
        assertNull(Instrument("SBERF", "", InstrumentKind.PREFERRED).positionFamily)
    }

    @Test
    fun mapsOfficialFieldsAndPreservesNullAndLargeIntegers() {
        val result = parse(page()).single()
        assertEquals("Si", result.family)
        assertEquals(false, result.physical)
        assertEquals(7475L, result.session)
        assertEquals(58L, result.sequence)
        assertEquals(1_767_991_800L, result.tradedAt)
        assertEquals(1_767_991_809L, result.publishedAt)
        assertNull(result.sessionDate)
        assertEquals(123L, result.receivedAt)
        assertEquals(-1301278L, result.net)
        assertEquals(3282087L, result.longContracts)
        assertEquals(-4583365L, result.signedShort)
        assertEquals(395L, result.longPersons)
        assertEquals(108L, result.shortPersons)
        val large = parse(page(row.replace("-1301278", "9007199254740993"))).single()
        assertEquals(9_007_199_254_740_993L, large.net)
        val fiz = parse(page(row.replace("\"YUR\"", "\"FIZ\"")
            .replace("null", "\"2026-01-12\""))).single()
        assertEquals(true, fiz.physical)
        assertEquals("2026-01-12", fiz.sessionDate)
        val earlier = row.replace("23:50", "23:45")
        assertEquals(2, parse(page("$row,$earlier")).size)
    }

    @Test
    fun rejectsMalformedNumbersShapesAndDuplicates() {
        listOf("\"7475\"", "7475.0", "7.475e3", "9223372036854775808", "2147483648").forEach {
            rejects(page(row.replace("7475", it)))
        }
        rejects(page(row.replace("7475", "07475")))
        rejects(page(row.replace("\"YUR\"", "\"OTHER\"")))
        rejects(page(row.replace("\"Si\"", "\"SI\"")))
        rejects(page(row.replace("2026-01-09", "2026-01-08")))
        rejects(page(row.replace("\"23:50:00\"", "\"23:50:99\"")))
        rejects(page(row.replace("null", "\"2026-02-29\"")))
        rejects(page("$row,$row"))
        rejects(page(List(1000) { row }.joinToString(",")))
        rejects(page(row.dropLast(1) + ",1]"))
        rejects(page().replace("\"seqnum\"", "\"sess_id\""))
        rejects(page().replace("\"seqnum\"", "\"extra\""))
        rejects("""{"futoi":{"columns":["ERROR_MESSAGE"],"data":[["provider message"]]}}""")
        rejects(page() + " trailing")
        rejects(page().replace("\"futoi\":", "\"futoi\":{},\"futoi\":"))
        rejects(page().replace("\"Si\"", "'Si'"))
    }

    @Test
    fun validatesBoundsWithoutTreatingThemAsCoverage() {
        assertEquals(1, parse(page(dates = "[]")).size)
        assertEquals(1, parse(page().substringBefore(",\"futoi.dates\"") + "}").size)
        rejects(page(dates = """[["2026-01-10","2026-01-09"]]"""))
        rejects(page(dates = """[["2020-01-03","2026-01-08"]]"""))
        rejects(page(dates = """[["2020-01-03","2026-01-09"],["2020-01-03","2026-01-09"]]"""))
        rejects(page().replace("\"columns\":[\"from\",\"till\"]", "\"columns\":[\"from\",\"from\"]"))
        assertEquals(0, parse(page(rows = "")).size)
    }
}
