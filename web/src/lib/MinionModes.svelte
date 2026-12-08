<script lang="ts">
  import * as Select from '$lib/components/ui/select';
  import type { Access, Approval } from './api';
  import { ACCESS_OPTIONS, APPROVAL_OPTIONS } from './modes';

  /**
   * The System access and Approval mode of a minion's client, or of its new clients: Read-only or Full, Ask or
   * Auto. A minion serves no plans, and a client with no access would be served nothing.
   */
  interface Props {
    access: Access;
    approval: Approval;
    disabled?: boolean;
    /** What the two choices are about, for screen readers, such as "New clients" or a client's name. */
    label: string;
    onChange: (access: Access, approval: Approval) => void;
  }

  let { access, approval, disabled = false, label, onChange }: Props = $props();

  const accesses = ACCESS_OPTIONS.filter((option) => option.value !== 'none');
  const approvals = APPROVAL_OPTIONS.filter((option) => option.value !== 'plan');
  const accessName = $derived(ACCESS_OPTIONS.find((option) => option.value === access)?.name ?? access);
  const approvalName = $derived(APPROVAL_OPTIONS.find((option) => option.value === approval)?.name ?? approval);
</script>

<div class="flex flex-wrap items-center gap-2">
  <Select.Root type="single" value={access} {disabled} onValueChange={(value) => onChange(value as Access, approval)}>
    <Select.Trigger
      size="sm"
      class={`minion-select min-w-28 ${access === 'full' ? 'text-amber-600 dark:text-amber-400' : ''}`}
      aria-label={`${label}: System access`}
      title="System access"
    >
      {accessName}
    </Select.Trigger>
    <Select.Content>
      {#each accesses as option (option.value)}
        <Select.Item value={option.value} label={option.name}>{option.name}</Select.Item>
      {/each}
    </Select.Content>
  </Select.Root>
  <Select.Root type="single" value={approval} {disabled} onValueChange={(value) => onChange(access, value as Approval)}>
    <Select.Trigger size="sm" class="minion-select min-w-24" aria-label={`${label}: Approval mode`} title="Approval mode">
      {approvalName}
    </Select.Trigger>
    <Select.Content>
      {#each approvals as option (option.value)}
        <Select.Item value={option.value} label={option.name}>{option.name}</Select.Item>
      {/each}
    </Select.Content>
  </Select.Root>
</div>
