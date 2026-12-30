package com.zanshin.desk

/**
 * Правила отображения профиля 0.7.0. Чистые функции без Android-зависимостей,
 * чтобы их поведение проверялось обычными JVM-тестами.
 */

/**
 * Бейдж GitHub на аватаре показывается только тем, кто вошёл ЧЕРЕЗ GitHub.
 * Наличие привязанного GitHub-аккаунта (githubUsername) само по себе не
 * включает бейдж: пользователь мог войти через Яндекс, почту или Google и
 * лишь привязать GitHub вторым способом.
 */
fun showsGithubBadge(user: User?): Boolean = user?.authProvider == "github"

/** Провайдер, которым authenticate-нута текущая сессия (в нижнем регистре), или null. */
fun authSource(user: User?): String? =
    user?.authProvider?.trim()?.lowercase()?.takeIf { it.isNotEmpty() }

/** Отображаемый GitHub login: `@octocat`. Для не-GitHub-пользователей null. */
fun githubHandle(user: User?): String? {
    val raw = user?.githubUsername?.trim()?.trimStart('@')?.trim().orEmpty()
    if (raw.isEmpty()) return null
    if (!raw.all { it.isLetterOrDigit() || it == '-' || it == '_' }) return null
    return "@$raw"
}

/** Отображаемое имя: GitHub display name, а если он пуст — login или email. */
fun profileDisplayName(user: User?): String? {
    if (user == null) return null
    return user.name.trim().takeIf { it.isNotEmpty() }
        ?: user.githubUsername?.trim()?.takeIf { it.isNotEmpty() }
        ?: user.email.trim().takeIf { it.isNotEmpty() }
        ?: "Аккаунт ZanshinDesk"
}
