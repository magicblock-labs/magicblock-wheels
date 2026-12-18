# /// script
# requires-python = ">=3.10"
# dependencies = ["solders==0.29.0"]
# ///
"""LiteSVM cases for the resize rent program, run by cargo test."""

import os
import unittest
from enum import IntEnum
from pathlib import Path

from solders.account import Account
from solders.instruction import AccountMeta, Instruction
from solders.keypair import Keypair
from solders.litesvm import LiteSVM
from solders.pubkey import Pubkey
from solders.system_program import ID as SYSTEM_PROGRAM, transfer, TransferParams
from solders.transaction import Transaction
from solders.transaction_metadata import FailedTransactionMetadata, TransactionMetadata
from solders.transaction_status import (
    InstructionErrorCustom,
    InstructionErrorFieldless,
    TransactionErrorInstructionError,
    TransactionErrorInsufficientFundsForRent,
)


class Policy(IntEnum):
    PREFUNDED = 0
    CALLER_MANAGED = 1
    PAY_ONLY = 2
    REFUND_ONLY = 3
    REFUND_PAYER = 4
    REFUND_VAULT = 5


EMPTY = bytes([7, 0])
FULL = bytes([7, 1] + [4] * 32)
DEPLOY_DIR = Path(
    os.environ.get("SBF_OUT_PATH", Path(__file__).resolve().parents[3] / "target/deploy")
)
PROGRAM_FILE = DEPLOY_DIR / "resize_rent_test.so"


class ResizeRentTests(unittest.TestCase):
    def setUp(self):
        self.vm = LiteSVM()
        self.program = Pubkey.new_unique()
        self.vm.add_program_from_file(self.program, PROGRAM_FILE)
        self.fee_payer, self.state, self.payer = Keypair(), Keypair(), Keypair()
        self.vault = Pubkey.new_unique()
        for address in (self.fee_payer.pubkey(), self.payer.pubkey(), self.vault):
            self.vm.set_account(address, Account(1_000_000_000, b"", SYSTEM_PROGRAM))
        self.minimum = self.vm.minimum_balance_for_rent_exemption
        self.other_state = Pubkey.new_unique()
        self.vm.set_account(
            self.other_state,
            Account(self.minimum(len(EMPTY)), EMPTY, self.program),
        )

    def set_state(self, data, lamports):
        self.vm.set_account(self.state.pubkey(), Account(lamports, data, self.program))

    def state_account(self):
        return self.vm.get_account(self.state.pubkey())

    def balances(self):
        addresses = (self.state.pubkey(), self.payer.pubkey(), self.vault)
        return tuple(self.vm.get_balance(address) for address in addresses)

    def send(self, policy, operation, *, payer_signs=True, writable_vault=True, after=()):
        self.vm.expire_blockhash()
        accounts = [
            AccountMeta(self.state.pubkey(), True, True),
            AccountMeta(self.other_state, False, True),
            AccountMeta(self.payer.pubkey(), payer_signs, True),
            AccountMeta(self.vault, False, writable_vault),
            AccountMeta(SYSTEM_PROGRAM, False, False),
        ]
        ix = Instruction(self.program, bytes([policy]) + operation, accounts)
        signers = [self.fee_payer, self.state]
        if payer_signs:
            signers.append(self.payer)
        tx = Transaction.new_signed_with_payer(
            [ix, *after], self.fee_payer.pubkey(), signers, self.vm.latest_blockhash()
        )
        return self.vm.send_transaction(tx)

    def succeed(self, *args, **kwargs):
        result = self.send(*args, **kwargs)
        self.assertIsInstance(result, TransactionMetadata, result)
        return result

    def reject(self, policy, operation, error, **kwargs):
        before = self.state_account(), self.balances()
        result = self.send(policy, operation, **kwargs)
        self.assertIsInstance(result, FailedTransactionMetadata, result)
        self.assertEqual(result.err(), TransactionErrorInstructionError(0, error))
        self.assertEqual((self.state_account(), self.balances()), before)

    def test_growth_transfers_only_the_shortfall(self):
        for policy in (Policy.PAY_ONLY, Policy.REFUND_PAYER, Policy.REFUND_VAULT):
            with self.subTest(policy=policy):
                self.set_state(EMPTY, self.minimum(2) + 500)
                state, payer, vault = self.balances()
                needed = self.minimum(34) - state
                self.succeed(policy, b"set", writable_vault=False)
                self.assertEqual(self.state_account().data, FULL)
                self.assertEqual(self.balances(), (self.minimum(34), payer - needed, vault))

    def test_prefunded_and_missing_payer(self):
        for policy in (Policy.PREFUNDED, Policy.REFUND_ONLY):
            with self.subTest(policy=policy):
                self.set_state(EMPTY, self.minimum(34) - 1)
                self.reject(policy, b"set", InstructionErrorCustom(0x444C000D))
                self.set_state(EMPTY, self.minimum(34))
                balances = self.balances()
                self.succeed(policy, b"set", payer_signs=False)
                self.assertEqual(self.state_account().data, FULL)
                self.assertEqual(self.balances(), balances)

    def test_caller_managed_allows_external_funding_after_resize(self):
        self.set_state(EMPTY, self.minimum(2))
        result = self.send(Policy.CALLER_MANAGED, b"set")
        self.assertIsInstance(result, FailedTransactionMetadata)
        self.assertIsInstance(result.err(), TransactionErrorInsufficientFundsForRent)
        top_up = transfer(
            TransferParams(
                from_pubkey=self.payer.pubkey(),
                to_pubkey=self.state.pubkey(),
                lamports=self.minimum(34) - self.minimum(2),
            )
        )
        self.succeed(Policy.CALLER_MANAGED, b"set", after=[top_up])
        self.assertEqual(self.state_account().data, FULL)
        self.assertEqual(self.state_account().lamports, self.minimum(34))

    def test_clear_refunds_only_released_rent(self):
        for policy in Policy:
            with self.subTest(policy=policy):
                self.set_state(FULL, self.minimum(34) + 500)
                state, payer, vault = self.balances()
                released = self.minimum(34) - self.minimum(2)
                self.succeed(policy, b"clear", payer_signs=False)
                self.assertEqual(self.state_account().data, EMPTY)
                if policy == Policy.REFUND_PAYER:
                    expected = state - released, payer + released, vault
                elif policy in (Policy.REFUND_ONLY, Policy.REFUND_VAULT):
                    expected = state - released, payer, vault + released
                else:
                    expected = state, payer, vault
                self.assertEqual(self.balances(), expected)

    def test_clear_then_set_in_one_instruction(self):
        full_rent = self.minimum(len(FULL))
        released = full_rent - self.minimum(len(EMPTY))
        for policy in (Policy.REFUND_PAYER, Policy.REFUND_VAULT):
            with self.subTest(policy=policy.name):
                self.set_state(FULL, full_rent)
                state, payer, vault = self.balances()
                self.succeed(policy, b"clear-and-set")
                to_vault = released if policy == Policy.REFUND_VAULT else 0
                self.assertEqual(self.state_account().data, FULL)
                self.assertEqual(self.balances(), (state, payer - to_vault, vault + to_vault))

    def test_refund_one_account_then_grow_another(self):
        full_rent = self.minimum(len(FULL))
        released = full_rent - self.minimum(len(EMPTY))
        self.set_state(FULL, full_rent)
        payer = self.vm.get_balance(self.payer.pubkey())
        vault = self.vm.get_balance(self.vault)

        self.succeed(Policy.REFUND_VAULT, b"clear-and-grow-other")

        self.assertEqual(self.state_account().data, EMPTY)
        self.assertEqual(self.state_account().lamports, self.minimum(len(EMPTY)))
        other_state = self.vm.get_account(self.other_state)
        self.assertEqual(other_state.data, FULL)
        self.assertEqual(other_state.lamports, full_rent)
        self.assertEqual(self.vm.get_balance(self.payer.pubkey()), payer - released)
        self.assertEqual(self.vm.get_balance(self.vault), vault + released)

    def test_refund_is_capped_by_balance_above_the_new_minimum(self):
        self.set_state(FULL, self.minimum(2) + 17)
        _, payer, vault = self.balances()
        self.succeed(Policy.REFUND_ONLY, b"clear")
        self.assertEqual(self.state_account().data, EMPTY)
        self.assertEqual(self.balances(), (self.minimum(2), payer, vault + 17))

    def test_nested_caps_charge_once_and_spare_slots_are_free(self):
        self.set_state(bytes([7, 0, 0]), self.minimum(3))
        _, payer, vault = self.balances()
        self.succeed(Policy.PAY_ONLY, b"push")
        self.assertEqual(self.state_account().data, bytes([7, 1, 5, 42, 0, 0, 0, 0]))
        expected = self.minimum(8), payer - (self.minimum(8) - self.minimum(3)), vault
        self.assertEqual(self.balances(), expected)
        self.succeed(Policy.PAY_ONLY, b"push", payer_signs=False)
        self.assertEqual(self.state_account().data, bytes([7, 2, 5, 42, 42, 0, 0, 0]))
        self.assertEqual(self.balances(), expected)

    def test_unchecked_guard_funds_growth(self):
        self.set_state(EMPTY, self.minimum(2))
        self.succeed(Policy.REFUND_PAYER, b"unchecked")
        self.assertEqual(self.state_account().data, EMPTY + bytes(32))
        self.assertEqual(self.state_account().lamports, self.minimum(34))

    def test_failures_preserve_bytes_and_balances(self):
        self.set_state(EMPTY, self.minimum(2))
        self.reject(
            Policy.PAY_ONLY, b"set", InstructionErrorFieldless.MissingRequiredSignature,
            payer_signs=False,
        )
        self.reject(Policy.PAY_ONLY, b"too-large", InstructionErrorFieldless.InvalidRealloc)
        balances = self.balances()
        self.succeed(Policy.PAY_ONLY, b"caught-transfer-error")
        self.assertEqual(self.balances(), balances)
        self.assertEqual(self.state_account().data, EMPTY)

        self.vm.set_account(self.payer.pubkey(), Account(1, b"", SYSTEM_PROGRAM))
        self.reject(Policy.PAY_ONLY, b"set", InstructionErrorFieldless.InsufficientFunds)
        self.set_state(FULL, self.minimum(34))
        self.reject(
            Policy.REFUND_ONLY, b"clear", InstructionErrorFieldless.InvalidArgument,
            writable_vault=False,
        )


if __name__ == "__main__":
    unittest.main(verbosity=2)
