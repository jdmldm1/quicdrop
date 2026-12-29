package app.quicdrop

object Status {
    private val lines = ArrayDeque<String>()

    @Synchronized fun add(line: String) {
        if (lines.size >= 100) lines.removeFirst()
        lines.addLast(line)
    }

    @Synchronized fun text(): String = lines.joinToString("\n")
}
