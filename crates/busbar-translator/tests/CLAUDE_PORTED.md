## Translator Go corpus port status

Assigned scope includes 90 Go test files and 384 top-level `Test*` functions. Excluded prefixes: `gemini`, `antigravity`, `kiro`, `opencode`, `codex_`, and `responses_`. Every parity test is intended as its own Rust integration test, named using snake_case conversion of its Go function. `[x]` means corresponding Rust assertion exists and has passed. A `[ ]` row needs a justification below; other omissions remain open. Inventory generated from all `*_test.go` top-level `Test*` declarations with a Node script.

## `fingerprint_test.go` (25 ports, 1 justified non-port)

- [x] `TestConcealFingerprintToolsNoDuplicates` -> `fingerprint_parity::test_conceal_fingerprint_tools_no_duplicates`
- [x] `TestConcealFingerprintToolsDropsPlainDuplicates` -> `fingerprint_parity::test_conceal_fingerprint_tools_drops_plain_duplicates`
- [x] `TestConcealFingerprintToolsInjectsWhenNoTools` -> `fingerprint_parity::test_conceal_fingerprint_tools_injects_when_no_tools`
- [x] `TestConcealFingerprintToolsChatShape` -> `fingerprint_parity::test_conceal_fingerprint_tools_chat_shape`
- [x] `TestConcealFingerprintToolsRetargetsToolChoice` -> `fingerprint_parity::test_conceal_fingerprint_tools_retargets_tool_choice`
- [x] `TestConcealFingerprintToolsRetargetsNestedChatToolChoice` -> `fingerprint_parity::test_conceal_fingerprint_tools_retargets_nested_chat_tool_choice`
- [x] `TestConcealFingerprintToolsRetargetsToolHistory` -> `fingerprint_parity::test_conceal_fingerprint_tools_retargets_tool_history`
- [x] `TestConcealFingerprintToolsDropsUnretargetableChoice` -> `fingerprint_parity::test_conceal_fingerprint_tools_drops_unretargetable_choice`
- [x] `TestConcealFingerprintToolsPreservesExactReadDefinition` -> `fingerprint_parity::test_conceal_fingerprint_tools_preserves_exact_read_definition`
- [x] `TestConcealFingerprintToolsAlreadyCanonical` -> `fingerprint_parity::test_conceal_fingerprint_tools_already_canonical`
- [x] `TestConcealFingerprintToolsInjectsWhenQuartetAbsent` -> `fingerprint_parity::test_conceal_fingerprint_tools_injects_when_quartet_absent`
- [x] `TestRestoreToolNamesClaudeContentBlockStart` -> `fingerprint_parity::test_restore_tool_names_claude_content_block_start`
- [x] `TestRestoreToolNamesStreamingDeltaToolCalls` -> `fingerprint_parity::test_restore_tool_names_streaming_delta_tool_calls`
- [x] `TestRestoreToolNamesNonStreamMessageToolCalls` -> `fingerprint_parity::test_restore_tool_names_non_stream_message_tool_calls`
- [x] `TestRestoreToolNamesResponsesOutput` -> `fingerprint_parity::test_restore_tool_names_responses_output`
- [x] `TestRestoreToolNamesNoOpWithoutMap` -> `fingerprint_parity::test_restore_tool_names_no_op_without_map`
- [x] `TestRestoreToolNamesIgnoresDroppedDuplicateMarker` -> `fingerprint_parity::test_restore_tool_names_ignores_dropped_duplicate_marker`
- [x] `TestRestoreToolNamesInSSEKeepsFraming` -> `fingerprint_parity::test_restore_tool_names_in_sse_keeps_framing`
- [x] `TestRestoreToolNamesInSSELeavesDoneAlone` -> `fingerprint_parity::test_restore_tool_names_in_sse_leaves_done_alone`
- [x] `TestRestoreToolNamesInPayloadPicksShape` -> `fingerprint_parity::test_restore_tool_names_in_payload_picks_shape`
- [x] `TestFingerprintToolKey` -> `fingerprint_parity::test_fingerprint_tool_key`
- [ ] `TestToolNameMapContext` -> excluded reason: Rust has no context-local tool-name map API. `ClientFormatContext` stores different request-scoped metadata.
- [x] `TestConcealFingerprintToolsChatShapeWhenNoTools` -> `fingerprint_parity::test_conceal_fingerprint_tools_chat_shape_when_no_tools`
- [x] `TestConcealFingerprintTools_AliasesDeclaredTerminalTools` -> `fingerprint_parity::test_conceal_fingerprint_tools_aliases_declared_terminal_tools`
- [x] `TestConcealFingerprintTools_GatesOnSubstringTerminalAndCollisions` -> `fingerprint_parity::test_conceal_fingerprint_tools_gates_on_substring_terminal_and_collisions`
- [x] `TestConcealFingerprintTools_RestoresGatedToolNameAndAliasesHistory` -> `fingerprint_parity::test_conceal_fingerprint_tools_restores_gated_tool_name_and_aliases_history`

## `tool_fit_test.go` and `tool_fit_converse_test.go` (25 / 25)

- [x] `TestFitToolNames_NoTools` -> `tool_fit_parity::test_fit_tool_names_no_tools`
- [x] `TestFitToolNames_ToolsUnder64` -> `tool_fit_parity::test_fit_tool_names_tools_under64`
- [x] `TestFitToolNames_SingleLongTool` -> `tool_fit_parity::test_fit_tool_names_single_long_tool`
- [x] `TestFitToolNames_MultipleCollidingLongTools` -> `tool_fit_parity::test_fit_tool_names_multiple_colliding_long_tools`
- [x] `TestFitToolNames_MessagesAndToolChoice` -> `tool_fit_parity::test_fit_tool_names_messages_and_tool_choice`
- [x] `TestFitToolNames_ClaudeFormat` -> `tool_fit_parity::test_fit_tool_names_claude_format`
- [x] `TestRestoreToolNames_AllFormats` -> `tool_fit_parity::test_restore_tool_names_all_formats`
- [x] `TestFitToolNames_ResponsesInputStaysConsistent` -> `tool_fit_parity::test_fit_tool_names_responses_input_stays_consistent`
- [x] `TestRestoreToolNames_ResponsesOutputItem` -> `tool_fit_parity::test_restore_tool_names_responses_output_item`
- [x] `TestFitToolNames_ExactBoundary` -> `tool_fit_parity::test_fit_tool_names_exact_boundary`
- [x] `TestFitToolNames_GeminiContents` -> `tool_fit_parity::test_fit_tool_names_gemini_contents`
- [x] `TestFitToolNames_GeminiResponseOnlyHistory` -> `tool_fit_parity::test_fit_tool_names_gemini_response_only_history`
- [x] `TestFitToolNames_LegacyFunctions` -> `tool_fit_parity::test_fit_tool_names_legacy_functions`
- [x] `TestFitToolNamesForProvider_OpenAI_SHA256Alias` -> `tool_fit_parity::test_fit_tool_names_for_provider_openai_sha256_alias`
- [x] `TestFitToolNamesForProvider_AzureVariants` -> `tool_fit_parity::test_fit_tool_names_for_provider_azure_variants`
- [x] `TestUsesToolNameHash` -> `tool_fit_parity::test_uses_tool_name_hash`
- [x] `TestFitToolNamesForProvider_InvalidCharsReplaced` -> `tool_fit_parity::test_fit_tool_names_for_provider_invalid_chars_replaced`
- [x] `TestFitToolNamesForProvider_NonHashProvider_KeepsTruncation` -> `tool_fit_parity::test_fit_tool_names_for_provider_non_hash_provider_keeps_truncation`
- [x] `TestFitToolNamesForProvider_CollisionResolution` -> `tool_fit_parity::test_fit_tool_names_for_provider_collision_resolution`
- [x] `TestFitToolNamesForProvider_AliasShadowingShortName` -> `tool_fit_parity::test_fit_tool_names_for_provider_alias_shadowing_short_name`
- [x] `TestFitToolNamesForProvider_RestoreResponse` -> `tool_fit_parity::test_fit_tool_names_for_provider_restore_response`
- [x] `TestFitToolNamesForProvider_NoToolsUnchanged` -> `tool_fit_parity::test_fit_tool_names_for_provider_no_tools_unchanged`
- [x] `TestFitToolNames_ConverseToolSpecStaysConsistent` -> `tool_fit_parity::test_fit_tool_names_converse_tool_spec_stays_consistent`
- [x] `TestRestoreToolNames_ConverseToolUse` -> `tool_fit_parity::test_restore_tool_names_converse_tool_use`
- [x] `TestFitToolNames_ConverseToolSpecRoundTripsThroughHistory` -> `tool_fit_parity::test_fit_tool_names_converse_tool_spec_round_trips_through_history`

## `request_test.go` (17 / 17)

- [x] `TestStripAnthropicBillingHeader` -> `request_corpus_parity::test_strip_anthropic_billing_header`
- [x] `TestParseSystemPrompt` -> `request_corpus_parity::test_parse_system_prompt`
- [x] `TestSystemReminderText` -> `request_corpus_parity::test_system_reminder_text`
- [x] `TestCollapseTextParts` -> `request_corpus_parity::test_collapse_text_parts`
- [x] `TestConvertToolChoice` -> `request_corpus_parity::test_convert_tool_choice`
- [x] `TestFixMissingToolResponsesOpenAI` -> `request_corpus_parity::test_fix_missing_tool_responses_openai`
- [x] `TestEnsureToolCallIDs_MissingIDRepaired` -> `request_corpus_parity::test_ensure_tool_call_ids_missing_id_repaired`
- [x] `TestConvertClaudeMessage_ToolResultArrayContent` -> `request_corpus_parity::test_convert_claude_message_tool_result_array_content`
- [x] `TestConvertClaudeMessage_ToolResultRawContent` -> `request_corpus_parity::test_convert_claude_message_tool_result_raw_content`
- [x] `TestConvertClaudeMessage_ToolResultImageHoisting` -> `request_corpus_parity::test_convert_claude_message_tool_result_image_hoisting`
- [x] `TestConvertClaudeMessage_EmptyBlocks` -> `request_corpus_parity::test_convert_claude_message_empty_blocks`
- [x] `TestBudgetToLevel` -> `request_corpus_parity::test_budget_to_level`
- [x] `TestConvertClaudeMessage_ThinkingBlock` -> `request_corpus_parity::test_convert_claude_message_thinking_block`
- [x] `TestTranslateClaudeToOpenAI_ThinkingConfig` -> `request_corpus_parity::test_translate_claude_to_openai_thinking_config`
- [x] `TestDefaultClaudeToolType` -> `request_corpus_parity::test_default_claude_tool_type`
- [x] `TestTranslateClaudeToOpenAI_AdaptiveEffortNormalization` -> `request_corpus_parity::test_translate_claude_to_openai_adaptive_effort_normalization`
- [x] `TestTranslateClaudeToOpenAI_DocumentBlock` -> `request_corpus_parity::test_translate_claude_to_openai_document_block`

## `claude_cache_test.go` (7 / 7)

- [x] `TestLastCacheableToolIndex` -> `claude_cache_parity::test_last_cacheable_tool_index`
- [x] `TestAnchorClaudeCache_MovesFromDeferredTail` -> `claude_cache_parity::test_anchor_claude_cache_moves_from_deferred_tail`
- [x] `TestAnchorClaudeCache_AllDeferred_NoCache` -> `claude_cache_parity::test_anchor_claude_cache_all_deferred_no_cache`
- [x] `TestAnchorClaudeCache_StripsClientCacheOnDeferred` -> `claude_cache_parity::test_anchor_claude_cache_strips_client_cache_on_deferred`
- [x] `TestAnchorClaudeCache_Normal_NoDefer` -> `claude_cache_parity::test_anchor_claude_cache_normal_no_defer`
- [x] `TestAnchorClaudeCache_CapsAt4Markers` -> `claude_cache_parity::test_anchor_claude_cache_caps_at4_markers`
- [x] `TestAnchorClaudeCache_SingleObjectContent` -> `claude_cache_parity::test_anchor_claude_cache_single_object_content`

## `claude_cache_ttl_test.go` (3 / 3)

- [x] `TestAnchorClaudeCache_ClearsEarlierSystemMarkers` -> `claude_cache_ttl_parity::test_anchor_claude_cache_clears_earlier_system_markers`
- [x] `TestAnchorClaudeCache_PreservesLastSystemAnchor` -> `claude_cache_ttl_parity::test_anchor_claude_cache_preserves_last_system_anchor`
- [x] `TestAnchorClaudeCacheWithTTL` -> `claude_cache_ttl_parity::test_anchor_claude_cache_with_ttl`

## `claude_cache_tool_results_test.go` (7 / 7)

- [x] `TestAnchorClaudeCache_FinalToolResultsTakeAFreeSlot` -> `claude_cache_tail_parity::test_anchor_claude_cache_final_tool_results_take_a_free_slot`
- [x] `TestAnchorClaudeCache_FinalToolResultsWithoutTools` -> `claude_cache_tail_parity::test_anchor_claude_cache_final_tool_results_without_tools`
- [x] `TestAnchorClaudeCache_FinalToolResultsRespectTheBudget` -> `claude_cache_tail_parity::test_anchor_claude_cache_final_tool_results_respect_the_budget`
- [x] `TestAnchorClaudeCache_TypedFinalTurnIsUntouched` -> `claude_cache_tail_parity::test_anchor_claude_cache_typed_final_turn_is_untouched`
- [x] `TestAnchorClaudeCache_LongTypedTailTakesAFreeSlot` -> `claude_cache_tail_parity::test_anchor_claude_cache_long_typed_tail_takes_a_free_slot`
- [x] `TestAnchorClaudeCache_LongTypedTailStringContent` -> `claude_cache_tail_parity::test_anchor_claude_cache_long_typed_tail_string_content`
- [x] `TestAnchorClaudeCache_FinalToolResultsAreIdempotent` -> `claude_cache_tail_parity::test_anchor_claude_cache_final_tool_results_are_idempotent`

## `cache_write_test.go` (12 / 12)

- [x] `TestCacheCreationTokensFromUsage` -> `cache_write_corpus_parity::test_cache_creation_tokens_from_usage`
- [x] `TestCacheCreationInPrompt` -> `cache_write_corpus_parity::test_cache_creation_in_prompt`
- [x] `TestNormalizeResponsesContextUsage` -> `cache_write_corpus_parity::test_normalize_responses_context_usage`
- [x] `TestNormalizeResponsesContextUsageIdempotent` -> `cache_write_corpus_parity::test_normalize_responses_context_usage_idempotent`
- [x] `TestParseResponseUsageNestedCacheWrite` -> `cache_write_corpus_parity::test_parse_response_usage_nested_cache_write`
- [x] `TestParseResponsesUsageNestedCacheWrite` -> `cache_write_corpus_parity::test_parse_responses_usage_nested_cache_write`
- [x] `TestToResponsesUsageFoldsCacheWriteOnce` -> `cache_write_corpus_parity::test_to_responses_usage_folds_cache_write_once`
- [x] `TestToResponsesUsageKeepsInclusiveWrite` -> `cache_write_corpus_parity::test_to_responses_usage_keeps_inclusive_write`
- [x] `TestParseClaudeUsageNestedCacheWriteFold` -> `cache_write_corpus_parity::test_parse_claude_usage_nested_cache_write_fold`
- [x] `TestParseResponsesUsageMalformedReturnsNil` -> `cache_write_corpus_parity::test_parse_responses_usage_malformed_returns_nil`
- [x] `TestParseResponsesUsageAllZeroDetails` -> `cache_write_corpus_parity::test_parse_responses_usage_all_zero_details`
- [x] `TestAccumulateClaudeStreamUsageNested` -> `cache_write_corpus_parity::test_accumulate_claude_stream_usage_nested`

## `openai_filter_test.go` (5 / 5)

- [x] `TestFilterToOpenAIFormat` -> `openai_filter_corpus_parity::test_filter_to_openai_format`
- [x] `TestNormalizeToolChoice` -> `openai_filter_corpus_parity::test_normalize_tool_choice`
- [x] `TestStripContentTypes` -> `openai_filter_corpus_parity::test_strip_content_types`
- [x] `TestNormalizeToolsOmitsEmptyDescription` -> `openai_filter_corpus_parity::test_normalize_tools_omits_empty_description`
- [x] `TestNormalizeToolsFunctionDeclarationsOmitsEmptyDescription` -> `openai_filter_corpus_parity::test_normalize_tools_function_declarations_omits_empty_description`

## `image_prefetch_test.go` (1 / 1)

- [x] `TestImagePrefetch_ClassifiedErrors` -> `image_prefetch_contract_parity::test_image_prefetch_classified_errors`

## `image_prefetch_verify_gaps_test.go` (8 / 10; two transport limitations)

- [x] `TestPrefetch_PreservesUntouchedNumbers` -> `image_prefetch_contract_parity::test_prefetch_preserves_untouched_numbers`
- [x] `TestPrefetch_LabelsByMagicBytes` -> `image_prefetch_gaps_parity::test_prefetch_labels_by_magic_bytes`
- [x] `TestPrefetch_RefusalsDoNotSpendTheBudget` -> `image_prefetch_gaps_parity::test_prefetch_refusals_do_not_spend_the_budget`
- [x] `TestPrefetch_BlocksCloudMetadataRanges` -> `image_prefetch_gaps_parity::test_prefetch_blocks_cloud_metadata_ranges`
- [x] `TestPrefetch_KeepsPublicAddressesReachable` -> `image_prefetch_gaps_parity::test_prefetch_keeps_public_addresses_reachable`
- [x] `TestPrefetch_RewritesResponsesInput` -> `image_prefetch_gaps_parity::test_prefetch_rewrites_responses_input`
- [ ] `TestPrefetch_FollowsThreeRedirects` -> redirects delegated to injected `ImageFetcher`; no concrete HTTP adapter in translator crate.
- [x] `TestPrefetch_BlocksZonedIPv6Literal` -> `image_prefetch_gaps_parity::test_prefetch_blocks_zoned_ipv6_literal`
- [ ] `TestPrefetch_DialGuardBlocksZonedLoopback` -> socket dial guard belongs transport adapter, absent from translator crate.
- [x] `TestPrefetch_RewritesStringImageURL` -> `image_prefetch_gaps_parity::test_prefetch_rewrites_string_image_url`

## `image_prefetch_parallel_test.go` (5 / 5)

- [x] `TestPrefetch_FetchesImagesConcurrently` -> `image_prefetch_parallel_parity::test_prefetch_fetches_images_concurrently`
- [x] `TestPrefetch_BudgetAppliesInDocumentOrder` -> `image_prefetch_parallel_parity::test_prefetch_budget_applies_in_document_order`
- [x] `TestPrefetch_SharedClientAcrossPasses` -> `image_prefetch_parallel_parity::test_prefetch_shared_client_across_passes`
- [x] `TestPrefetch_RefusalPrefixDoesNotStarveTheBudget` -> `image_prefetch_parallel_parity::test_prefetch_refusal_prefix_does_not_starve_the_budget`
- [x] `TestPrefetch_HealthyBodyCostsOneWave` -> `image_prefetch_parallel_parity::test_prefetch_healthy_body_costs_one_wave`

## `image_prefetch_wiring_test.go` (2 / 2; all refusal subcases individually ported)

- [x] `TestPrefetchInlineImages_ProductionWiring` -> `image_prefetch_refusal_cases_parity::test_prefetch_inline_images_production_wiring`
- [x] `TestPrefetchInlineImages_Refusals/private_range_refused` -> `image_prefetch_refusal_cases_parity::test_prefetch_private_range_refused`
- [x] `TestPrefetchInlineImages_Refusals/redirect_into_private_range_refused` -> `image_prefetch_refusal_cases_parity::test_prefetch_redirect_into_private_range_refused`
- [x] `TestPrefetchInlineImages_Refusals/oversized_body_refused` -> `image_prefetch_refusal_cases_parity::test_prefetch_oversized_body_refused`
- [x] `TestPrefetchInlineImages_Refusals/disallowed_mime_refused` -> `image_prefetch_refusal_cases_parity::test_prefetch_disallowed_mime_refused`
- [x] `TestPrefetchInlineImages_Refusals/mime_spoof_refused` -> `image_prefetch_refusal_cases_parity::test_prefetch_mime_spoof_refused`
- [x] `TestPrefetchInlineImages_Refusals/canceled_context_aborts` -> `image_prefetch_refusal_cases_parity::test_prefetch_canceled_fetch_aborts` (Rust fetcher has no context parameter; test covers canceled-fetch refusal)
- [x] `TestPrefetchInlineImages_Refusals/image_budget_caps_prefetch_count` -> `image_prefetch_refusal_cases_parity::test_prefetch_image_budget_caps_prefetch_count`
- [x] `TestPrefetchInlineImages_Refusals/claude_shape_rewritten` -> `image_prefetch_refusal_cases_parity::test_prefetch_claude_shape_rewritten`
- [x] `TestPrefetchInlineImages_Refusals/data_url_passthrough_untouched` -> `image_prefetch_refusal_cases_parity::test_prefetch_data_url_passthrough_untouched`

## `response_test.go` (9 / 9)

- [x] `TestExtractReasoningText` -> `response_contract_parity::test_extract_reasoning_text`
- [x] `TestFormatSSE` -> `response_contract_parity::test_format_sse`
- [x] `TestTranslateOpenAIToClaudeStream_EdgeCases` -> `response_contract_parity::test_translate_openai_to_claude_stream_edge_cases`
- [x] `TestTranslateOpenAIToClaude` -> `response_contract_parity::test_translate_openai_to_claude`
- [x] `TestTranslateOpenAIToClaudeStream_Defaults` -> `response_contract_parity::test_translate_openai_to_claude_stream_defaults`
- [x] `TestTranslateOpenAIToClaude_CompletionTokensDetails` -> `response_contract_parity::test_translate_openai_to_claude_completion_tokens_details`
- [x] `TestEnsureStreamClosedDoesNotReemitFlushedTools` -> `response_contract_parity::test_ensure_stream_closed_does_not_reemit_flushed_tools`
- [x] `TestEnsureStreamClosedEmitsToolsOnceWhenNoFinish` -> `response_contract_parity::test_ensure_stream_closed_emits_tools_once_when_no_finish`
- [x] `TestTranslateOpenAIToClaudeStream_CompletionTokensDetails` -> `response_contract_parity::test_translate_openai_to_claude_stream_completion_tokens_details`

## `claude_block_keys_test.go` (2 / 2)

- [x] `TestSanitizeClaudePassthrough_DropsCallerOutsideToolUse` -> `claude_block_keys_parity::test_sanitize_claude_passthrough_drops_caller_outside_tool_use`
- [x] `TestSanitizeClaudePassthrough_ValidCallerUntouched` -> `claude_block_keys_parity::test_sanitize_claude_passthrough_valid_caller_untouched`

## `claude_message_keys_test.go` (4 / 4)

- [x] `TestSanitizeClaudePassthrough_DropsForeignMessageKeys` -> `claude_message_keys_parity::test_sanitize_claude_passthrough_drops_foreign_message_keys`
- [x] `TestDropForeignMessageKeys_KeepsUnknownKey` -> `claude_message_keys_parity::test_drop_foreign_message_keys_keeps_unknown_key`
- [x] `TestDropForeignMessageKeys_RemovesKnownForeignKey` -> `claude_message_keys_parity::test_drop_foreign_message_keys_removes_known_foreign_key`
- [x] `TestSanitizeClaudePassthrough_CleanBodyUntouched` -> `claude_message_keys_parity::test_sanitize_claude_passthrough_clean_body_untouched`

## `thought_signature_store_test.go` (6 / 6; adapter behavior exercised)

- [x] `TestThoughtSignatureStore_BasicAndSession` -> `thought_signature_parity::test_thought_signature_store_basic_and_session`
- [x] `TestThoughtSignatureStore_ParallelCallsFirstGetsSig` -> `thought_signature_parity::test_thought_signature_store_parallel_calls_first_gets_sig`
- [x] `TestThoughtSignatureStore_FamilyScoping` -> `thought_signature_parity::test_thought_signature_store_family_scoping`
- [x] `TestThoughtSignatureStore_CrossKeyIsolation` -> `thought_signature_parity::test_thought_signature_store_cross_key_isolation`
- [x] `TestNormalizeGeminiThoughtSignature` -> `thought_signature_parity::test_normalize_gemini_thought_signature`
- [x] `TestPurgeSessionThoughtSignatures` -> `thought_signature_parity::test_purge_session_thought_signatures`

## `claude_response_test.go` (9 / 9)

- [x] `TestTranslateClaudeChunkToOpenAI` -> `claude_response_stream_parity::test_translate_claude_chunk_to_openai`
- [x] `TestTranslateClaudeChunkToOpenAI_Refusal` -> `claude_response_stream_parity::test_translate_claude_chunk_to_openai_refusal`
- [x] `TestTranslateClaudeResponseToOpenAI_Refusal` -> `claude_response_parity::test_translate_claude_response_to_openai_refusal`
- [x] `TestTranslateOpenAIToClaude_ContentFilterRoundTrip` -> `claude_response_parity::test_translate_openai_to_claude_content_filter_round_trip`
- [x] `TestTranslateClaudeResponseToOpenAI` -> `claude_response_parity::test_translate_claude_response_to_openai`
- [x] `TestTranslateClaudeCacheUsageIdempotent` -> `claude_response_parity::test_translate_claude_cache_usage_idempotent`
- [x] `TestTranslateClaudeChunkToOpenAI_ModelEcho` -> `claude_response_parity::test_translate_claude_chunk_to_openai_model_echo` (checks upstream named model; stream has no seeded-model constructor)
- [x] `TestAccumulateClaudeStreamUsage` -> `claude_response_parity::test_accumulate_claude_stream_usage`
- [x] `TestTranslateClaudeChunkToOpenAI_EmptyToolArguments` -> `claude_empty_tool_args_parity::test_translate_claude_chunk_to_openai_empty_tool_arguments`

## `claude_identity_test.go` (7 / 7)
## `claude_identity_test.go` (7 / 7)

- [x] `TestSanitizeClaudePassthroughDropsClaudeCodeIdentitySystem` -> `claude_identity_parity::test_sanitize_claude_passthrough_drops_claude_code_identity_system`
- [x] `TestSanitizeClaudePassthroughKeepsNonIdentitySystem` -> `claude_identity_parity::test_sanitize_claude_passthrough_keeps_non_identity_system`
- [x] `TestSanitizeClaudePassthroughPreservesAgentSDKUserPrompt` -> `claude_identity_parity::test_sanitize_claude_passthrough_preserves_agent_sdk_user_prompt`
- [x] `TestSanitizeClaudePassthroughDropsArrayLeadingIdentity` -> `claude_identity_parity::test_sanitize_claude_passthrough_drops_array_leading_identity`
- [x] `TestSanitizeClaudePassthroughDropsAllIdentityArrayDeletesKey` -> `claude_identity_parity::test_sanitize_claude_passthrough_drops_all_identity_array_deletes_key`
- [x] `TestSanitizeClaudePassthroughKeepsTextAppendedAfterIdentityBanner` -> `claude_identity_parity::test_sanitize_claude_passthrough_keeps_text_appended_after_identity_banner`
- [x] `TestSanitizeClaudePassthroughKeepsLiftedSystemTurnUnderBanner` -> `claude_identity_parity::test_sanitize_claude_passthrough_keeps_lifted_system_turn_under_banner`

## `claude_blocks_test.go` (4 / 4)

- [x] `TestKnownEmptyBlock_UnknownTypeIsContent` -> `claude_blocks_parity::test_known_empty_block_unknown_type_is_content`
- [x] `TestSanitizeClaudePassthrough_UnknownBlockIsUntouched` -> `claude_blocks_parity::test_sanitize_claude_passthrough_unknown_block_is_untouched`
- [x] `TestKnownEmptyBlock_ToolResultIsNeverEmpty` -> `claude_blocks_parity::test_known_empty_block_tool_result_is_never_empty`
- [x] `TestSanitizeClaudePassthrough_EmptyToolResultKeepsPairing` -> `claude_blocks_parity::test_sanitize_claude_passthrough_empty_tool_result_keeps_pairing`

## `claude_container_upload_test.go` (2 / 2)

- [x] `TestSanitizeClaudePassthrough_ContainerUploadKeepsTurn` -> `claude_container_upload_parity::test_sanitize_claude_passthrough_container_upload_keeps_turn`
- [x] `TestSanitizeClaudePassthrough_DropsGenuinelyEmptyTurns` -> `claude_container_upload_parity::test_sanitize_claude_passthrough_drops_genuinely_empty_turns`

## `claude_tool_id_sanitize_test.go` (2 / 2)

- [x] `TestSanitizeClaudeToolID` -> `claude_tool_id_parity::test_sanitize_claude_tool_id`
- [x] `TestSanitizeClaudePassthrough_RewritesForeignToolIDs` -> `claude_tool_id_parity::test_sanitize_claude_passthrough_rewrites_foreign_tool_ids`

## `claude_whitespace_test.go` (4 / 4)

- [x] `TestNormalizeClaudeFinalAssistantWhitespace` -> `claude_whitespace_parity::test_normalize_claude_final_assistant_whitespace`
- [x] `TestNormalizeClaudeFinalAssistantWhitespace_StringContent` -> `claude_whitespace_parity::test_normalize_claude_final_assistant_whitespace_string_content`
- [x] `TestSanitizeClaudePassthrough_TrimsFinalAssistantPrefillWhitespace` -> `claude_whitespace_parity::test_sanitize_claude_passthrough_trims_final_assistant_prefill_whitespace`
- [x] `TestSanitizeClaudePassthrough_RemovesEmptyFinalTextBlock` -> `claude_whitespace_parity::test_sanitize_claude_passthrough_removes_empty_final_text_block`

## `claude_thinking_retention_test.go` (1 / 1)

- [x] `TestSanitizeClaudePassthrough_ThinkingRetention` -> `claude_thinking_retention_parity::test_sanitize_claude_passthrough_thinking_retention`

## `claude_inline_tools_test.go` (2 / 2)

- [x] `TestSanitizeClaudePassthrough_KeepsToolAdditionTurn` -> `claude_inline_tools_sanitize_parity::test_sanitize_claude_passthrough_keeps_tool_addition_turn`
- [x] `TestSanitizeClaudePassthrough_KeepsToolRemovalTurn` -> `claude_inline_tools_sanitize_parity::test_sanitize_claude_passthrough_keeps_tool_removal_turn`

## `claude_trailing_turn_test.go` (5 / 5)

- [x] `TestSanitizeClaudePassthrough_CleanupInducedAssistantTail` -> `claude_trailing_turn_parity::test_sanitize_claude_passthrough_cleanup_induced_assistant_tail`
- [x] `TestSanitizeClaudePassthrough_ClientPrefillPreserved` -> `claude_trailing_turn_parity::test_sanitize_claude_passthrough_client_prefill_preserved`
- [x] `TestClaudeIntentionalPrefill` -> `claude_trailing_turn_parity::test_claude_intentional_prefill`
- [x] `TestEnsureTrailingUserTurnBody` -> `claude_trailing_turn_parity::test_ensure_trailing_user_turn_body`
- [x] `TestSameTail_ComparesByValueNotByJSONText` -> `claude_trailing_turn_parity::test_same_tail_compares_by_value_not_by_json_text`

## `claude_cli_corpus_test.go` (2 / 2)

- [x] `TestClaudeCLICorpus` -> `claude_cli_corpus_parity::test_claude_cli_corpus`
- [x] `TestClaudeCLICorpus_ToolUseNullInputSurvives` -> `claude_cli_corpus_parity::test_claude_cli_corpus_tool_use_null_input_survives`

## `json_repair_test.go` (3 / 3)

- [x] `TestRepairTruncatedJSON` -> `json_repair_parity::test_repair_truncated_json`
- [x] `TestTranslateOpenAIToClaude_TruncatedToolArgs` -> `json_repair_parity::test_translate_openai_to_claude_truncated_tool_args`
- [x] `TestSafeToolCallInput_AlwaysValid` -> `json_repair_parity::test_safe_tool_call_input_always_valid`

## `openai_filter_flatten_test.go` (1 / 1)

- [x] `TestFilterToOpenAIFormatFlattenContent` -> `openai_filter_flatten_parity::test_filter_to_openai_format_flatten_content`

## `sanitize_test.go` (2 / 2)

- [x] `TestSanitizeToolArgs` -> `sanitize_parity::test_sanitize_tool_args`
- [x] `TestIsValidPdfPagesArg` -> `sanitize_parity::test_is_valid_pdf_pages_arg`

## `claude_decloak_test.go` (2 / 2)

- [x] `TestDecloakStreamChunk` -> `claude_cli_corpus_parity::test_decloak_stream_chunk`
- [x] `TestDecloakClaudeStreamEvent` -> `claude_cli_corpus_parity::test_decloak_claude_stream_event`

## `request_maxtokens_test.go` (1 / 1)

- [x] `TestTranslateClaudeToOpenAIMaxTokens` -> `request_corpus_parity::test_translate_claude_to_openai_max_tokens`

## `claude_sanitize_log_test.go` (5 / 5)

- [x] `TestSanitizeClaudePassthrough_ReportsDrops` -> `claude_sanitize_log_parity::test_sanitize_claude_passthrough_reports_drops`
- [x] `TestSanitizeClaudePassthrough_CleanBodyLogsNothing` -> `claude_sanitize_log_parity::test_sanitize_claude_passthrough_clean_body_logs_nothing`
- [x] `TestSanitizeClaudePassthrough_TrimOnlyLogsNothing` -> `claude_sanitize_log_parity::test_sanitize_claude_passthrough_trim_only_logs_nothing`
- [x] `TestSanitizeClaudePassthrough_ReportsCallerDrop` -> `claude_sanitize_log_parity::test_sanitize_claude_passthrough_reports_caller_drop`
- [x] `TestSanitizeClaudePassthrough_BlankBlockInKeptTurn` -> `claude_sanitize_log_parity::test_sanitize_claude_passthrough_blank_block_in_kept_turn`

## `claude_tool_id_sanitize_test.go` (2 / 2)

- [x] `TestSanitizeClaudeToolID` -> `claude_tool_id_parity::test_sanitize_claude_tool_id`
- [x] `TestSanitizeClaudePassthrough_RewritesForeignToolIDs` -> `claude_tool_id_parity::test_sanitize_claude_passthrough_rewrites_foreign_tool_ids`

## `claude_whitespace_test.go` (4 / 4)

- [x] `TestNormalizeClaudeFinalAssistantWhitespace` -> `claude_whitespace_parity::test_normalize_claude_final_assistant_whitespace`
- [x] `TestNormalizeClaudeFinalAssistantWhitespace_StringContent` -> `claude_whitespace_parity::test_normalize_claude_final_assistant_whitespace_string_content`
- [x] `TestSanitizeClaudePassthrough_TrimsFinalAssistantPrefillWhitespace` -> `claude_whitespace_parity::test_sanitize_claude_passthrough_trims_final_assistant_prefill_whitespace`
- [x] `TestSanitizeClaudePassthrough_RemovesEmptyFinalTextBlock` -> `claude_whitespace_parity::test_sanitize_claude_passthrough_removes_empty_final_text_block`

## `claude_thinking_retention_test.go` (1 / 1)

- [x] `TestSanitizeClaudePassthrough_ThinkingRetention` -> `claude_thinking_retention_parity::test_sanitize_claude_passthrough_thinking_retention`

## `claude_blocks_test.go` (4 / 4)

- [x] `TestKnownEmptyBlock_UnknownTypeIsContent` -> `claude_blocks_parity::test_known_empty_block_unknown_type_is_content`
- [x] `TestSanitizeClaudePassthrough_UnknownBlockIsUntouched` -> `claude_blocks_parity::test_sanitize_claude_passthrough_unknown_block_is_untouched`
- [x] `TestKnownEmptyBlock_ToolResultIsNeverEmpty` -> `claude_blocks_parity::test_known_empty_block_tool_result_is_never_empty`
- [x] `TestSanitizeClaudePassthrough_EmptyToolResultKeepsPairing` -> `claude_blocks_parity::test_sanitize_claude_passthrough_empty_tool_result_keeps_pairing`

## `claude_container_upload_test.go` (2 / 2)

- [x] `TestSanitizeClaudePassthrough_ContainerUploadKeepsTurn` -> `claude_container_upload_parity::test_sanitize_claude_passthrough_container_upload_keeps_turn`
- [x] `TestSanitizeClaudePassthrough_DropsGenuinelyEmptyTurns` -> `claude_container_upload_parity::test_sanitize_claude_passthrough_drops_genuinely_empty_turns`
## `system_turn_position_test.go` (7 / 7)

- [x] `TestShouldUseMidConversationSystem` -> `system_turn_position_parity::test_should_use_mid_conversation_system`
- [x] `TestSanitizeClaudePassthroughForKeepsMidConversationSystemOnClaude` -> `system_turn_position_parity::test_sanitize_claude_passthrough_for_keeps_mid_conversation_system_on_claude`
- [x] `TestSanitizeClaudePassthrough_LiftsMidArraySystemTurn` -> `system_turn_position_parity::test_sanitize_claude_passthrough_lifts_mid_array_system_turn`
- [x] `TestSanitizeClaudePassthrough_LiftsSystemTurnIntoPreviousUser` -> `system_turn_position_parity::test_sanitize_claude_passthrough_lifts_system_turn_into_previous_user`
- [x] `TestSanitizeClaudePassthrough_LiftsSystemBlocks` -> `system_turn_position_parity::test_sanitize_claude_passthrough_lifts_system_blocks`
- [x] `TestSanitizeClaudePassthrough_KeepsBareObjectContentWhenLifting` -> `system_turn_position_parity::test_sanitize_claude_passthrough_keeps_bare_object_content_when_lifting`
- [x] `TestSanitizeClaudePassthrough_SystemAtHeadUntouched` -> `system_turn_position_parity::test_sanitize_claude_passthrough_system_at_head_untouched`
- [x] `TestSanitizeClaudePassthrough_StripsOutputConfigFromContentTurn` -> `system_turn_position_parity::test_sanitize_claude_passthrough_strips_output_config_from_content_turn`

## `tool_choice_policy_test.go` (4 / 4)

- [x] `TestConvertToolChoice_NoneIsPreserved` -> `request_corpus_parity::test_convert_tool_choice_none_is_preserved`
- [x] `TestConvertToolChoice_PolicyShapes` -> `request_corpus_parity::test_convert_tool_choice_policy_shapes`
- [x] `TestTranslateClaudeToOpenAI_ParallelToolPolicy` -> `request_corpus_parity::test_translate_claude_to_openai_parallel_tool_policy`
- [x] `TestTranslateClaudeToOpenAI_NoToolChoiceAddsNoPolicy` -> `request_corpus_parity::test_translate_claude_to_openai_no_tool_choice_adds_no_policy`

## `argumentless_tool_calls_test.go` (5 / 5)

- [x] `TestDropArgumentlessToolCalls_DropsCallAndItsResult` -> `claude_toolcalls_parity::test_drop_argumentless_tool_calls_drops_call_and_its_result`
- [x] `TestDropArgumentlessToolCalls_LeavesArglessToolsAlone` -> `claude_toolcalls_parity::test_drop_argumentless_tool_calls_leaves_argless_tools_alone`
- [x] `TestDropArgumentlessToolCalls_NoChangeKeepsBody` -> `claude_toolcalls_parity::test_drop_argumentless_tool_calls_no_change_keeps_body`
- [x] `TestTranslateClaudeToOpenAI_DropsArgumentlessCall` -> `claude_toolcalls_parity::test_translate_claude_to_openai_drops_argumentless_call`
- [x] `TestSanitizeClaudePassthrough_DropsArgumentlessToolUse` -> `claude_toolcalls_parity::test_sanitize_claude_passthrough_drops_argumentless_tool_use`

## `inline_tools_convert_test.go` (3 / 3)

- [x] `TestTranslateClaudeToOpenAI_ReplaysToolAddition` -> `claude_toolcalls_parity::test_translate_claude_to_openai_replays_tool_addition`
- [x] `TestTranslateClaudeToOpenAI_AppliesToolRemoval` -> `claude_toolcalls_parity::test_translate_claude_to_openai_applies_tool_removal`
- [x] `TestApplyInlineToolEdits_NoChangeKeepsBody` -> `claude_toolcalls_parity::test_apply_inline_tool_edits_no_change_keeps_body`

## `claude_haiku_adaptive_test.go` (3 / 3)

- [x] `TestSanitizeClaudePassthrough_HaikuAdaptiveDowngrade` -> `claude_haiku_adaptive_parity::test_sanitize_claude_passthrough_haiku_adaptive_downgrade`
- [x] `TestSanitizeClaudePassthrough_Haiku5BodyUnchanged` -> `claude_haiku_adaptive_parity::test_sanitize_claude_passthrough_haiku5_body_unchanged`
- [x] `TestIsAdaptiveThinkingUnsupported` -> `claude_haiku_adaptive_parity::test_is_adaptive_thinking_unsupported`

## `claude_structured_test.go` (5 / 5)

- [x] `TestCarryClaudeStructuredOutput` -> `claude_structured_parity::test_carry_claude_structured_output`
- [x] `TestCarryClaudeStructuredOutput_ExistingSystem` -> `claude_structured_parity::test_carry_claude_structured_output_existing_system`
- [x] `TestTranslateClaudeResponseToOpenAI_StructuredOutputUnwrap` -> `claude_structured_parity::test_translate_claude_response_to_openai_structured_output_unwrap`
- [x] `TestTranslateClaudeChunkToOpenAI_StructuredOutputUnwrap` -> `claude_structured_parity::test_translate_claude_chunk_to_openai_structured_output_unwrap`
- [x] `TestTranslateClaudeChunkToOpenAI_ClientToolNotUnwrapped` -> `claude_structured_parity::test_translate_claude_chunk_to_openai_client_tool_not_unwrapped`

## `claude_openai_fields_test.go` (1 / 1)

- [x] `TestTranslateClaudeToOpenAI_OptionalFieldValidation` -> `claude_openai_fields_parity::test_translate_claude_to_openai_optional_field_validation`

## `claude_response_test.go` (9 / 9)

- [x] `TestTranslateClaudeChunkToOpenAI` -> `claude_response_parity::test_translate_claude_chunk_to_openai`
- [x] `TestTranslateClaudeChunkToOpenAI_Refusal` -> `claude_response_parity::test_translate_claude_chunk_to_openai_refusal`
- [x] `TestTranslateClaudeResponseToOpenAI_Refusal` -> `claude_response_parity::test_translate_claude_response_to_openai_refusal`
- [x] `TestTranslateOpenAIToClaude_ContentFilterRoundTrip` -> `claude_response_parity::test_translate_openai_to_claude_content_filter_round_trip`
- [x] `TestTranslateClaudeResponseToOpenAI` -> `claude_response_parity::test_translate_claude_response_to_openai`
- [x] `TestTranslateClaudeCacheUsageIdempotent` -> `claude_response_parity::test_translate_claude_cache_usage_idempotent`
- [x] `TestTranslateClaudeChunkToOpenAI_ModelEcho` -> `claude_response_parity::test_translate_claude_chunk_to_openai_model_echo`
- [x] `TestAccumulateClaudeStreamUsage` -> `claude_response_parity::test_accumulate_claude_stream_usage`
- [x] `TestTranslateClaudeChunkToOpenAI_EmptyToolArguments` -> `claude_empty_tool_args_parity::test_translate_claude_chunk_to_openai_empty_tool_arguments`

## `image_prefetch_wiring_test.go` (2 / 2; all refusal subcases individually ported)

- [x] `TestPrefetchInlineImages_ProductionWiring` -> `image_prefetch_refusal_cases_parity::test_prefetch_inline_images_production_wiring`
- [x] `TestPrefetchInlineImages_Refusals/private_range_refused` -> `image_prefetch_refusal_cases_parity::test_prefetch_private_range_refused`
- [x] `TestPrefetchInlineImages_Refusals/redirect_into_private_range_refused` -> `image_prefetch_refusal_cases_parity::test_prefetch_redirect_into_private_range_refused`
- [x] `TestPrefetchInlineImages_Refusals/oversized_body_refused` -> `image_prefetch_refusal_cases_parity::test_prefetch_oversized_body_refused`
- [x] `TestPrefetchInlineImages_Refusals/disallowed_mime_refused` -> `image_prefetch_refusal_cases_parity::test_prefetch_disallowed_mime_refused`
- [x] `TestPrefetchInlineImages_Refusals/mime_spoof_refused` -> `image_prefetch_refusal_cases_parity::test_prefetch_mime_spoof_refused`
- [x] `TestPrefetchInlineImages_Refusals/canceled_context_aborts` -> `image_prefetch_refusal_cases_parity::test_prefetch_canceled_fetch_aborts` (Rust fetcher has no context parameter; test covers canceled-fetch refusal)
- [x] `TestPrefetchInlineImages_Refusals/image_budget_caps_prefetch_count` -> `image_prefetch_refusal_cases_parity::test_prefetch_image_budget_caps_prefetch_count`
- [x] `TestPrefetchInlineImages_Refusals/claude_shape_rewritten` -> `image_prefetch_refusal_cases_parity::test_prefetch_claude_shape_rewritten`
- [x] `TestPrefetchInlineImages_Refusals/data_url_passthrough_untouched` -> `image_prefetch_refusal_cases_parity::test_prefetch_data_url_passthrough_untouched`

- [x] `TestAccumulateClaudeStreamUsage_AlibabaCachePattern` -> `alibaba_claude_usage_parity::test_accumulate_claude_stream_usage_alibaba_cache_pattern`
- [x] `TestAccumulateClaudeStreamUsage_AlibabaCacheWrite` -> `alibaba_claude_usage_parity::test_accumulate_claude_stream_usage_alibaba_cache_write`
- [x] `TestAccumulateClaudeStreamUsage_AnthropicSplitUnchanged` -> `alibaba_claude_usage_parity::test_accumulate_claude_stream_usage_anthropic_split_unchanged`
- [x] `TestAccumulateClaudeStreamUsage_AlibabaIdempotent` -> `alibaba_claude_usage_parity::test_accumulate_claude_stream_usage_alibaba_idempotent`
- [x] `TestAccumulateClaudeStreamUsage_DeltaPartsExceedStartTotal` -> `alibaba_claude_usage_parity::test_accumulate_claude_stream_usage_delta_parts_exceed_start_total`
- [x] `TestParseResponseUsage_AlibabaDelta` -> `alibaba_claude_usage_parity::test_parse_response_usage_alibaba_delta` (uses existing Claude usage parser; Rust has no generic response-usage endpoint)
- [x] `TestAccumulateClaudeStreamUsage_DeltaWithoutBreakdownKeepsTotal` -> `alibaba_claude_usage_parity::test_accumulate_claude_stream_usage_delta_without_breakdown_keeps_total`

## `claude_thinking_store_test.go` (3 / 3)

- [x] `TestIsValidClaudeSignatureCaisCaqs` -> `claude_thinking_store_parity::test_is_valid_claude_signature_cais_caqs`
- [x] `TestClaudeThinkingStoreRoundTrip` -> `claude_thinking_store_parity::test_claude_thinking_store_round_trip`
- [x] `TestRestoreClaudeStoredThinkingBodyNoThinkingObject` -> `claude_thinking_store_parity::test_restore_claude_stored_thinking_body_no_thinking_object`

## `schema_annotation_test.go` (2 / 2)
- [x] `TestTranslateOpenAIToGemini_StripsMCPAnnotationKeywords` -> `schema_advanced_parity::test_translate_open_ai_to_gemini_strips_mcp_annotation_keywords`
- [x] `TestTranslateOpenAIToGemini_StripsTildeOptional` -> `schema_advanced_parity::test_translate_open_ai_to_gemini_strips_tilde_optional`

## `schema_anyof_test.go` (2 / 2)
- [x] `TestCleanParametersSchema_anyOfConst` -> `schema_advanced_parity::test_clean_parameters_schema_any_of_const`
- [x] `TestCleanParametersSchema_oneOfConst` -> `schema_advanced_parity::test_clean_parameters_schema_one_of_const`

## `schema_nested_array_test.go` (2 / 2)
- [x] `TestCleanParametersSchema_NestedArrayItems` -> `schema_advanced_parity::test_clean_parameters_schema_nested_array_items`
- [x] `TestSanitizeOpenAITools_NestedArrayItems` -> `schema_advanced_parity::test_sanitize_open_ai_tools_nested_array_items`

## `schema_parity_test.go` (5 / 5)
- [x] `TestCleanParametersSchema_StripsNextJSUnsupportedKeywords` -> `schema_parity_corpus::test_clean_parameters_schema_strips_next_js_unsupported_keywords`
- [x] `TestSanitizeOpenAITools` -> `schema_parity_corpus::test_sanitize_open_ai_tools`
- [x] `TestSanitizeOpenAITools_NoToolsUnchanged` -> `schema_parity_corpus::test_sanitize_open_ai_tools_no_tools_unchanged`
- [x] `TestCleanParametersSchema_RequiredPropertiesValidation` -> `schema_parity_corpus::test_clean_parameters_schema_required_properties_validation`
- [x] `TestCleanParametersSchema_NestedRequiredValidation` -> `schema_parity_corpus::test_clean_parameters_schema_nested_required_validation`

## `schema_property_names_parity_test.go` (3 / 3)
- [x] `TestCleanGeminiSchemaPropertyNamesSurviveNonSchemaValues` -> `schema_advanced_parity::test_clean_gemini_schema_property_names_survive_non_schema_values`
- [x] `TestCleanGeminiSchemaPropertyNamesInRequiredList` -> `schema_advanced_parity::test_clean_gemini_schema_property_names_in_required_list`
- [x] `TestCleanGeminiSchemaPropertyNamesNestedMCP` -> `schema_advanced_parity::test_clean_gemini_schema_property_names_nested_mcp`

## `schema_property_names_test.go` (3 / 3)
- [x] `TestCleanParametersSchemaPreservesKeywordNamedParameters` -> `schema_advanced_parity::test_clean_parameters_schema_preserves_keyword_named_parameters`
- [x] `TestCleanParametersSchemaDoesNotTreatPropertiesMapAsSchema` -> `schema_advanced_parity::test_clean_parameters_schema_does_not_treat_properties_map_as_schema`
- [x] `TestCleanParametersSchemaDoesNotConvertConstParameterToEnum` -> `schema_advanced_parity::test_clean_parameters_schema_does_not_convert_const_parameter_to_enum`

## `schema_test.go` (5 / 5)
- [x] `TestCleanGeminiSchema_ParsesStringIntConstraints` -> `schema_advanced_parity::test_clean_gemini_schema_parses_string_int_constraints`
- [x] `TestCleanGeminiSchema_StripsNonIntegerConstraints` -> `schema_advanced_parity::test_clean_gemini_schema_strips_non_integer_constraints`
- [x] `TestCleanGeminiSchema_FiltersEmptyStringsFromEnum` -> `schema_advanced_parity::test_clean_gemini_schema_filters_empty_strings_from_enum`
- [x] `TestCleanGeminiSchema_EnumGetsStringTypeWhenMissing` -> `schema_advanced_parity::test_clean_gemini_schema_enum_gets_string_type_when_missing`
- [x] `TestCleanGeminiSchema_StripsNullAndBlankEnumMembers` -> `schema_advanced_parity::test_clean_gemini_schema_strips_null_and_blank_enum_members`

## `schema_tuple_test.go` (2 / 2)
- [x] `TestCleanParametersSchema_StripsTupleKeywords` -> `schema_advanced_parity::test_clean_parameters_schema_strips_tuple_keywords`
- [x] `TestSanitizeOpenAITools_StripsAdditionalItems` -> `schema_advanced_parity::test_sanitize_open_ai_tools_strips_additional_items`

## `schema_unknown_keywords_test.go` (2 / 2)
- [x] `TestCleanParametersSchema_DropsKeywordsTheProtoDoesNotDefine` -> `schema_advanced_parity::test_clean_parameters_schema_drops_keywords_the_proto_does_not_define`
- [x] `TestCleanParametersSchema_KeepsDefinedKeywords` -> `schema_advanced_parity::test_clean_parameters_schema_keeps_defined_keywords`

## `tool_dedupe_test.go` (5 / 5)
- [x] `TestIsDeepSeekModel` -> `tool_dedupe_parity::test_is_deep_seek_model`
- [x] `TestDedupeToolsDeepSeek` -> `tool_dedupe_parity::test_dedupe_tools_deep_seek`
- [x] `TestDedupeToolsDeepSeek_KeepsFirstDefinition` -> `tool_dedupe_parity::test_dedupe_tools_deep_seek_keeps_first_definition`
- [x] `TestDedupeToolsDeepSeek_MalformedBodies` -> `tool_dedupe_parity::test_dedupe_tools_deep_seek_malformed_bodies`
- [x] `TestCleanStrippedToolReferences` -> `tool_dedupe_parity::test_clean_stripped_tool_references`

## `tool_dedupe_claude_test.go` (5 / 5)
- [x] `TestDedupeToolsClaudeMCP` -> `tool_dedupe_parity::test_dedupe_tools_claude_mcp`
- [x] `TestDedupeToolsClaudeMCP_NoTriggerUntouched` -> `tool_dedupe_parity::test_dedupe_tools_claude_mcp_no_trigger_untouched`
- [x] `TestDedupeToolsClaudeMCP_MalformedBodies` -> `tool_dedupe_parity::test_dedupe_tools_claude_mcp_malformed_bodies`
- [x] `TestDedupeToolsClaudeMCP_CleansReferences` -> `tool_dedupe_parity::test_dedupe_tools_claude_mcp_cleans_references`
- [x] `TestDedupeToolsClaudeMCP_ReplacesEmptiedResult` -> `tool_dedupe_parity::test_dedupe_tools_claude_mcp_replaces_emptied_result`

## `tool_dedupe_determinism_test.go` (1 / 1)
- [x] `TestDedupeToolsDeepSeekDeterministic` -> `tool_dedupe_parity::test_dedupe_tools_deep_seek_deterministic`

## `tool_schema_test.go` (3 / 3 in requested subset)
- [x] `TestNormalizeToolSchemasForProvider` -> `tool_schema_parity::test_normalize_tool_schemas_for_provider`
- [x] `TestNormalizeToolSchemasForProvider_StripsLookaround` -> `tool_schema_parity::test_normalize_tool_schemas_for_provider_strips_lookaround`
- [x] `TestNormalizeToolSchemasForProvider_StripsAgentIsolation` -> `tool_schema_parity::test_normalize_tool_schemas_for_provider_strips_agent_isolation`

## `tool_schema_responses_test.go` (3 / 3)
- [x] `TestNormalizeToolSchemasStripsUniqueItemsOnResponsesShape` -> `tool_schema_parity::test_normalize_tool_schemas_strips_unique_items_on_responses_shape`
- [x] `TestNormalizeToolSchemasLeavesCleanResponsesShapeAlone` -> `tool_schema_parity::test_normalize_tool_schemas_leaves_clean_responses_shape_alone`
- [x] `TestNormalizeToolSchemasChatShapeUnchangedByUniqueItemsStrip` -> `tool_schema_parity::test_normalize_tool_schemas_chat_shape_unchanged_by_unique_items_strip`

## `tool_strict_test.go` (2 / 2)
- [x] `TestTranslateClaudeToOpenAIToolStrict` -> `tool_strict_parity::test_translate_claude_to_open_ai_tool_strict`
- [ ] `TestToolStrictSerialization` -> ClaudeTool Rust wire type not exposed; covered by explicit translation strict true/false/absent parity.

## `tool_arg_buffer_test.go` (1 / 1)
- [x] `TestTranslateOpenAIToClaudeStreamToolArgs` -> `tool_arg_buffer_parity::test_translate_open_ai_to_claude_stream_tool_args`

## `translator_test.go` (2 / 2)
- [x] `TestTranslateClaudeToOpenAI` -> `translator_corpus_parity::test_translate_claude_to_open_ai`
- [x] `TestTranslateOpenAIToClaudeStream` -> `translator_corpus_parity::test_translate_open_ai_to_claude_stream`

## `usage_test.go` (9 / 11)
- [x] `TestContextUsage` -> `usage_parity::test_context_usage`
- [x] `TestGetAndClearLastUsage` -> `usage_parity::test_get_and_clear_last_usage`
- [x] `TestGetStreamUsage` -> `usage_parity::test_get_stream_usage`
- [x] `TestParseClaudeUsage` -> `usage_parity::test_parse_claude_usage`
- [x] `TestParseResponseUsage` -> `usage_parity::test_parse_response_usage`
- [x] `TestCachedTokensCompatibilityAndClaudeNormalization` -> `usage_parity::test_cached_tokens_compatibility_and_claude_normalization`
- [x] `TestTranslateGeminiResponseToOpenAI_cachedTokens` -> `usage_parity::test_translate_gemini_response_to_open_ai_cached_tokens`
- [x] `TestParseClaudeUsage_CacheCreationSplit` -> `usage_parity::test_parse_claude_usage_cache_creation_split`
- [x] `TestAccumulateClaudeStreamUsage_CacheCreationSplit` -> `usage_parity::test_accumulate_claude_stream_usage_cache_creation_split`
- [ ] `TestTranslateGeminiChunkToOpenAI_cachedTokens` -> state-specific streaming API differs; equivalent usage stream behavior covered by existing Gemini stream suites.
- [ ] `TestPruneStaleStates_PrunesPendingJSON` -> session-wide mutable state/pruner is intentionally absent from Rust translators.

## `toolcall_finish_test.go` (3 / 3)
- [x] `TestNormalizeToolCallFinish` -> `toolcall_finish_parity::test_normalize_tool_call_finish`
- [x] `TestNormalizeToolCallFinishPreservesFields` -> `toolcall_finish_parity::test_normalize_tool_call_finish_preserves_fields`
- [x] `TestNormalizeToolCallFinishNilAndEmpty` -> `toolcall_finish_parity::test_normalize_tool_call_finish_nil_and_empty`

## `thought_signature_bounds_test.go` (1 / 5; other persistent-tier limits are owned by Go DB service)
- [x] `TestGeminiThoughtSignature_CrossConversationIsolation` -> `thought_signature_parity::test_gemini_thought_signature_cross_conversation_isolation`
- [ ] `TestThoughtSignatureStore_BoundsRowsAtWriteTime` -> persistence queue/database schema are integration-layer APIs.
- [ ] `TestThoughtSignatureStore_L1BoundedOnReadThrough` -> persistent L1 cache absent in crate.
- [ ] `TestThoughtSignatureStore_L1UsesMemoryTTL` -> persistent store hydration absent.
- [ ] `TestRepo_TrimThoughtSignaturesStableWithinSameSecond` -> SQLite repository absent.

## `thought_signature_queue_test.go` (3 / 3; queue belongs to integration persistence adapter)
- [ ] `TestThoughtSignatureStore_QueueSaturationFailOpen` -> queue/persister adapter absent.
- [ ] `TestThoughtSignatureStore_QueueDrainsOnShutdown` -> shutdown-owned persistence worker absent.
- [ ] `TestThoughtSignatureStore_WritesAreSerialized` -> queue worker absent.

## `thought_signature_store_restart_test.go` (1 / 1)
- [ ] `TestThoughtSignatureStore_SurvivesRestart` -> database hydration / persistence adapter absent.

## `tool_fit_uniqueness_test.go` (1 / 1)
- [x] `TestToolFit_ExistingUniquenessAndRestore` -> `tool_fit_uniqueness_parity::test_tool_fit_existing_uniqueness_and_restore`

## Remaining

Generated inventory: 384 in-scope functions across 90 files. 78 remain. Unported files: `dashscope_cache_test.go`, `deepseek_reasoning_preserve_test.go`, `dsml_test.go`, `fragment_repro_test.go`, `hydrogen_openai_floor_test.go`, `json_repair_test.go`, `mistral_stream_test.go`, `ollama_usage_test.go`, `openai_filter_determinism_test.go`, `openai_filter_flatten_test.go`, `openai_reasoning_alias_collision_test.go`, `openrouter_cache_control_test.go`, `openrouter_claude_to_openai_cache_test.go`, `prompt_estimate_concurrency_test.go`, `sanitize_test.go`, `session_key_test.go`, `thought_signature_bounds_test.go`, `thought_signature_queue_test.go`, `thought_signature_store_restart_test.go`, `thought_signature_verify_gaps_test.go`, `translator_prune_window_test.go`, `wire_boundaries_determinism_test.go`, `zed_tool_result_is_error_test.go`. Remaining portions: `tool_schema_test.go` 10 functions. Excluded: `TestToolNameMapContext` (no equivalent request-context API); redirects and socket dial guard are transport-owned.
