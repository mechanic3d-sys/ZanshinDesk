package com.zanshin.desk

/**
 * Правила отображения профиля 0.7.0. Чистые функции без Android-зависимостей,
 * чтобы их поведение проверялось обычными JVM-тестами.
 */

/**
 * Бейдж GitHub на аватаре показывается только тем, кто вошёл ЧЕРЕЗ GitHub.
 * Наличие привязанного GitHub-аккаунта (github) само по себе не включает
 * бейдж: пользователь мог войти через Яндекс, почту или Google и лишь
 * привязать GitHub вторым способом.
 */
fun showsGithubBadge(user: User?): Boolean = user?.authProvider == "github"

/** Провайдер, которым authenticate-нута текущая сессия (в нижнем регистре), или null. */
fun authSource(user: User?): String? =
    user?.authProvider?.trim()?.lowercase()?.takeIf { it.isNotEmpty() }

/** Отображаемый GitHub login: `@octocat`. Для пользователей без GitHub — null. */
fun githubHandle(user: User?): String? {
    val raw = user?.github?.login?.trim()?.trimStart('@')?.trim().orEmpty()
    if (raw.isEmpty()) return null
    if (!raw.all { it.isLetterOrDigit() || it == '-' || it == '_' }) return null
    return "@$raw"
}

/** Отображаемое имя: имя профиля, затем GitHub name/login, затем email. */
fun profileDisplayName(user: User?): String? {
    if (user == null) return null
    return user.name.trim().takeIf { it.isNotEmpty() }
        ?: user.github?.name?.trim()?.takeIf { it.isNotEmpty() }
        ?: user.github?.login?.trim()?.takeIf { it.isNotEmpty() }
        ?: user.email.trim().takeIf { it.isNotEmpty() }
        ?: "Аккаунт ZanshinDesk"
}
