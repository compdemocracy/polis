/**
 * The narrative box: the one place an owner's sealed model API key can be
 * opened. A small x86_64 instance, up only while narrative jobs are queued,
 * that runs one program (the narrative worker) and nothing else.
 *
 * ## Turning it on
 *
 *     npx cdk synth                              # untouched stack; nothing here exists
 *     npx cdk synth -c enableNarrativeBox=true   # adds the resources below
 *     npx cdk synth -c enableNarrativeBox=true -c narrativeBoxImageDigest=sha256:<64 hex>
 *
 * Keep passing the flag once deployed. Without it CloudFormation deletes the
 * group, the template and the roles; the sealing key, the image repository and
 * the log group are retained, so no sealed key becomes unreadable by accident.
 *
 * ## What it provisions
 *
 *   1. The sealing key: an asymmetric KMS key (RSA_4096, ENCRYPT_DECRYPT),
 *      alias/polis-narrative-sealing. The CLI seals an owner's key on the
 *      owner's own machine to its public half (RSAES_OAEP_SHA_256); the private
 *      half never leaves KMS. Its key policy is the boundary:
 *        - Decrypt, with RSAES_OAEP_SHA_256 only, to the narrative box's role,
 *          and an explicit deny of Decrypt to every other principal;
 *        - ReEncrypt and CreateGrant denied to everyone (either would let a
 *          principal open what was sealed without Decrypt);
 *        - the public key readable in this account, so it can be published for
 *          the CLI;
 *        - key administration (policy, tags, alias, enable/disable, deletion)
 *          to the account's IAM administrators, with no cryptographic use.
 *      Encrypt is granted to nobody: sealing happens outside KMS.
 *   2. polis-narrative-box launch template: Amazon Linux 2023 x86_64 (as every
 *      template but the Graviton math worker), t3a.nano, IMDSv2 required with
 *      hop limit 1, an encrypted gp3 root, shutdown terminates, a public
 *      address for outbound calls only, no inbound rule. User data arms the
 *      hard cap first, then the idle stop, then starts the worker.
 *   3. polis-narrative-box Auto Scaling group, 0 to 1 box, held at 0. The Delphi
 *      box's job daemon starts the box by setting the group's desired capacity
 *      to 1 when Postgres shows narrative work queued, and to 0 when none is.
 *      The box takes itself out of the group (decrementing it) when idle or at
 *      its hard cap.
 *   4. polis-narrative-box instance role: KMS Decrypt on the sealing key; read
 *      of the narrative database login's secret, by name; and what the box
 *      needs to run at all (pull the narrative image, write its own log group,
 *      leave its own group). No managed policy: in particular NOT the
 *      SecretsManagerReadWrite every other box carries (cdk/iamRoles.ts), and
 *      no SSM, so no command can be sent into the box.
 *   5. On the Delphi box's role, one policy: set the desired capacity of this
 *      one group, and remove a box from it. No ec2:RunInstances and no
 *      iam:PassRole: whoever calls RunInstances may replace a template's user
 *      data, and no IAM condition can stop that, so a launch permission would
 *      let any program on the Delphi box start a box that runs its own script
 *      with this role, and open every key.
 *   6. ECR repository polis/narrative (immutable tags). The box pulls its image
 *      by digest, from narrativeBoxImageDigest; the digest is part of the
 *      template, so changing the program that can open keys is a CDK deploy.
 *      With no digest the box logs that and leaves its group at once.
 *   7. The database accepts connections from the box's security group.
 *
 * The narrative database login (role polis_narrative_worker, migration 000054)
 * is provisioned by the owner, with its password in Secrets Manager under
 * narrativeLoginSecretName (default polis-narrative-login; JSON with username
 * and password); nothing here creates it.
 *
 * What the worker program must do on this box (it is not part of this file):
 * touch the file named by POLIS_NARRATIVE_ACTIVITY_FILE whenever it claims or
 * works a job (the idle stop reads its time), keep nothing on the box, and
 * never write a key to a log. The container runs with core dumps off, a
 * read-only root, no capabilities, and the host's network (one program on the
 * box, so IMDS hop limit 1 reaches the role's credentials).
 *
 * No Lambda and no scheduled sweeper: the box takes itself away.
 */
import * as cdk from 'aws-cdk-lib';
import * as autoscaling from 'aws-cdk-lib/aws-autoscaling';
import * as ec2 from 'aws-cdk-lib/aws-ec2';
import * as ecr from 'aws-cdk-lib/aws-ecr';
import * as iam from 'aws-cdk-lib/aws-iam';
import * as kms from 'aws-cdk-lib/aws-kms';
import * as logs from 'aws-cdk-lib/aws-logs';
import * as rds from 'aws-cdk-lib/aws-rds';
import { Construct } from 'constructs';

export const NARRATIVE_BOX_CONTEXT = 'enableNarrativeBox';
export const NARRATIVE_BOX_NAME = 'polis-narrative-box';
export const NARRATIVE_BOX_TAG_KEY = 'polis:narrative-box';
export const NARRATIVE_BOX_TAG_VALUE = 'narrative';
/** One type: x86_64 (the architecture the build box builds), 2 burstable vCPU, 0.5 GiB. */
export const NARRATIVE_BOX_INSTANCE_TYPE = 't3a.nano';
/** Hard cap from boot: the box leaves its group and powers off. Narratives may be slow. */
export const NARRATIVE_BOX_HARD_CAP_MINUTES = 120;
/** Idle stop: the worker has not touched its activity file this long. */
export const NARRATIVE_BOX_IDLE_MINUTES = 10;
export const NARRATIVE_BOX_ROOT_GIB = 10;
export const NARRATIVE_SEALING_KEY_ALIAS = 'alias/polis-narrative-sealing';
/** The only algorithm the CLI seals with (RSA_4096, OAEP with SHA-256). */
export const NARRATIVE_SEALING_ALGORITHM = 'RSAES_OAEP_SHA_256';
export const NARRATIVE_IMAGE_REPOSITORY = 'polis/narrative';
export const NARRATIVE_LOGIN_SECRET_DEFAULT = 'polis-narrative-login';
export const NARRATIVE_LOG_GROUP = '/polis/narrative-box';
const DIGEST = /^sha256:[0-9a-f]{64}$/;

export const narrativeBoxEnabled = (scope: Construct): boolean =>
  [true, 'true'].includes(scope.node.tryGetContext(NARRATIVE_BOX_CONTEXT));

/** Key administration with no cryptographic use and no CreateGrant. */
export const NARRATIVE_KEY_ADMIN_ACTIONS = [
  'kms:DescribeKey', 'kms:GetKeyPolicy', 'kms:ListKeyPolicies', 'kms:ListResourceTags',
  'kms:ListGrants', 'kms:RevokeGrant', 'kms:PutKeyPolicy', 'kms:UpdateKeyDescription',
  'kms:EnableKey', 'kms:DisableKey', 'kms:TagResource', 'kms:UntagResource',
  'kms:CreateAlias', 'kms:UpdateAlias', 'kms:DeleteAlias',
  'kms:ScheduleKeyDeletion', 'kms:CancelKeyDeletion',
];

export interface NarrativeBoxProps {
  readonly vpc: ec2.IVpc;
  readonly database: rds.IDatabaseInstance;
  /** The database name on the instance (cdk/db.ts). */
  readonly databaseName: string;
  /** The Delphi box's role (cdk/delphiRole.ts), where the job daemon runs. */
  readonly delphiRole: iam.IRole;
  /** Secrets Manager NAME of the narrative worker's database login. */
  readonly loginSecretName: string;
  /** sha256 digest of the narrative image in polis/narrative, or undefined. */
  readonly imageDigest?: string;
}

export class NarrativeBox extends Construct {
  public readonly key: kms.Key;
  public readonly boxRole: iam.Role;
  public readonly launchTemplate: ec2.LaunchTemplate;
  public readonly group: autoscaling.AutoScalingGroup;
  public readonly repository: ecr.Repository;

  constructor(scope: Construct, id: string, props: NarrativeBoxProps) {
    super(scope, id);
    if (props.imageDigest !== undefined && !DIGEST.test(props.imageDigest)) {
      throw new Error('narrativeBoxImageDigest must be sha256: followed by 64 lowercase hex digits');
    }
    if (!/^[A-Za-z0-9/_+=.@-]{1,512}$/.test(props.loginSecretName)) {
      throw new Error('narrativeLoginSecretName must be a plain Secrets Manager name');
    }
    const { account, region, partition } = cdk.Stack.of(this);
    const groupArn =
      `arn:${partition}:autoscaling:${region}:${account}:autoScalingGroup:*:autoScalingGroupName/${NARRATIVE_BOX_NAME}`;

    // ------------------------------------------------------------- box role
    this.boxRole = new iam.Role(this, 'BoxRole', {
      roleName: NARRATIVE_BOX_NAME,
      description: 'Narrative box: opens sealed owner keys (KMS Decrypt) and reads its own database login',
      assumedBy: new iam.ServicePrincipal('ec2.amazonaws.com'),
    });

    // ---------------------------------------------------------- sealing key
    const accountRoot = new iam.AccountRootPrincipal();
    this.key = new kms.Key(this, 'SealingKey', {
      description: 'Seals owners model API keys; only the narrative box may decrypt',
      keySpec: kms.KeySpec.RSA_4096,
      keyUsage: kms.KeyUsage.ENCRYPT_DECRYPT,
      removalPolicy: cdk.RemovalPolicy.RETAIN,
      pendingWindow: cdk.Duration.days(30),
      policy: new iam.PolicyDocument({
        statements: [
          new iam.PolicyStatement({
            sid: 'KeyAdministrationNoCryptographicUse',
            principals: [accountRoot],
            actions: NARRATIVE_KEY_ADMIN_ACTIONS,
            resources: ['*'],
          }),
          new iam.PolicyStatement({
            sid: 'ReadPublicKeyForTheCli',
            principals: [accountRoot],
            actions: ['kms:GetPublicKey'],
            resources: ['*'],
          }),
          new iam.PolicyStatement({
            sid: 'DecryptOnlyOnTheNarrativeBox',
            principals: [new iam.ArnPrincipal(this.boxRole.roleArn)],
            actions: ['kms:Decrypt'],
            resources: ['*'],
            conditions: { StringEquals: { 'kms:EncryptionAlgorithm': NARRATIVE_SEALING_ALGORITHM } },
          }),
          new iam.PolicyStatement({
            sid: 'NoDecryptForAnyOtherPrincipal',
            effect: iam.Effect.DENY,
            principals: [new iam.AnyPrincipal()],
            actions: ['kms:Decrypt'],
            resources: ['*'],
            conditions: { ArnNotEquals: { 'aws:PrincipalArn': this.boxRole.roleArn } },
          }),
          new iam.PolicyStatement({
            sid: 'NoReEncryptNoGrants',
            effect: iam.Effect.DENY,
            principals: [new iam.AnyPrincipal()],
            actions: ['kms:ReEncryptFrom', 'kms:ReEncryptTo', 'kms:CreateGrant'],
            resources: ['*'],
          }),
        ],
      }),
    });
    this.key.addAlias(NARRATIVE_SEALING_KEY_ALIAS);
    this.boxRole.addToPolicy(new iam.PolicyStatement({
      sid: 'OpenSealedOwnerKeys',
      actions: ['kms:Decrypt'],
      resources: [this.key.keyArn],
      conditions: { StringEquals: { 'kms:EncryptionAlgorithm': NARRATIVE_SEALING_ALGORITHM } },
    }));

    // ------------------------------------------------------ database login
    this.boxRole.addToPolicy(new iam.PolicyStatement({
      sid: 'ReadNarrativeDatabaseLogin',
      actions: ['secretsmanager:GetSecretValue'],
      resources: [`arn:${partition}:secretsmanager:${region}:${account}:secret:${props.loginSecretName}-*`],
    }));

    // ------------------------------------ what the box needs to run at all
    this.repository = new ecr.Repository(this, 'Repository', {
      repositoryName: NARRATIVE_IMAGE_REPOSITORY,
      imageTagMutability: ecr.TagMutability.IMMUTABLE,
      imageScanOnPush: true,
      removalPolicy: cdk.RemovalPolicy.RETAIN,
      lifecycleRules: [{ description: 'Keep the last 20 images', maxImageCount: 20 }],
    });
    // GetAuthorizationToken has no resource type; the pull itself is scoped.
    this.boxRole.addToPolicy(new iam.PolicyStatement({
      sid: 'EcrLogin', actions: ['ecr:GetAuthorizationToken'], resources: ['*'],
    }));
    this.boxRole.addToPolicy(new iam.PolicyStatement({
      sid: 'PullNarrativeImageOnly',
      actions: ['ecr:BatchGetImage', 'ecr:GetDownloadUrlForLayer', 'ecr:BatchCheckLayerAvailability'],
      resources: [this.repository.repositoryArn],
    }));
    const logGroup = new logs.LogGroup(this, 'Logs', {
      logGroupName: NARRATIVE_LOG_GROUP,
      retention: logs.RetentionDays.ONE_MONTH,
      removalPolicy: cdk.RemovalPolicy.RETAIN,
    });
    this.boxRole.addToPolicy(new iam.PolicyStatement({
      sid: 'WriteOwnLogs',
      actions: ['logs:CreateLogStream', 'logs:PutLogEvents'],
      resources: [logGroup.logGroupArn],
    }));
    this.boxRole.addToPolicy(new iam.PolicyStatement({
      sid: 'LeaveOwnGroup',
      actions: ['autoscaling:TerminateInstanceInAutoScalingGroup'],
      resources: [groupArn],
    }));

    // ------------------------------------------------------ launch template
    const securityGroup = new ec2.SecurityGroup(this, 'BoxSg', {
      vpc: props.vpc,
      description: 'Narrative box: no inbound, egress only',
      allowAllOutbound: true,
    });
    // The rule is this construct's own resource, not one under the database's
    // security group: the existing groups depend on the database, and a rule
    // there would add to every one of their DependsOn lists.
    new ec2.CfnSecurityGroupIngress(this, 'DatabaseIngress', {
      groupId: props.database.connections.securityGroups[0].securityGroupId,
      sourceSecurityGroupId: securityGroup.securityGroupId,
      ipProtocol: 'tcp',
      fromPort: 5432,
      toPort: 5432,
      description: 'Narrative box (its own login)',
    });
    this.launchTemplate = new ec2.LaunchTemplate(this, 'LaunchTemplate', {
      launchTemplateName: NARRATIVE_BOX_NAME,
      versionDescription: 'Narrative box: the narrative worker only',
      machineImage: new ec2.AmazonLinuxImage({
        generation: ec2.AmazonLinuxGeneration.AMAZON_LINUX_2023,
        cpuType: ec2.AmazonLinuxCpuType.X86_64,
      }),
      instanceType: new ec2.InstanceType(NARRATIVE_BOX_INSTANCE_TYPE),
      role: this.boxRole,
      securityGroup,
      associatePublicIpAddress: true,
      userData: narrativeBoxUserData({
        region,
        imageRef: props.imageDigest ? `${this.repository.repositoryUri}@${props.imageDigest}` : undefined,
        loginSecretName: props.loginSecretName,
        databaseHost: props.database.dbInstanceEndpointAddress,
        databasePort: props.database.dbInstanceEndpointPort,
        databaseName: props.databaseName,
        keyArn: this.key.keyArn,
        logGroupName: NARRATIVE_LOG_GROUP,
      }),
      instanceInitiatedShutdownBehavior: ec2.InstanceInitiatedShutdownBehavior.TERMINATE,
      requireImdsv2: true,
      httpTokens: ec2.LaunchTemplateHttpTokens.REQUIRED,
      httpPutResponseHopLimit: 1,
      detailedMonitoring: false,
      blockDevices: [{
        deviceName: '/dev/xvda',
        volume: ec2.BlockDeviceVolume.ebs(NARRATIVE_BOX_ROOT_GIB, {
          volumeType: ec2.EbsDeviceVolumeType.GP3,
          encrypted: true,
          deleteOnTermination: true,
        }),
      }],
    });

    // ------------------------------------------------------------ the group
    // Held at 0. No desiredCapacity here, so a deploy never resets the size
    // the job daemon set.
    this.group = new autoscaling.AutoScalingGroup(this, 'Group', {
      autoScalingGroupName: NARRATIVE_BOX_NAME,
      vpc: props.vpc,
      vpcSubnets: { subnetType: ec2.SubnetType.PUBLIC },
      launchTemplate: this.launchTemplate,
      minCapacity: 0,
      maxCapacity: 1,
    });
    cdk.Tags.of(this.group).add(NARRATIVE_BOX_TAG_KEY, NARRATIVE_BOX_TAG_VALUE, { applyToLaunchedInstances: true });

    // ------------------------------------ the job daemon on the Delphi box
    new iam.Policy(this, 'DelphiStartsNarrativeBox', {
      roles: [props.delphiRole],
      statements: [
        new iam.PolicyStatement({
          sid: 'SizeTheNarrativeGroupOnly',
          actions: ['autoscaling:SetDesiredCapacity', 'autoscaling:TerminateInstanceInAutoScalingGroup'],
          resources: [groupArn],
        }),
        // Read-only, and with no resource-level authorization.
        new iam.PolicyStatement({
          sid: 'ObserveTheNarrativeGroup',
          actions: ['autoscaling:DescribeAutoScalingGroups'],
          resources: ['*'],
        }),
      ],
    });

    new cdk.CfnOutput(this, 'SealingKeyArn', {
      value: this.key.keyArn,
      description: 'Narrative sealing key; its public key (kms get-public-key) is what the CLI pins',
    });
    new cdk.CfnOutput(this, 'GroupName', {
      value: NARRATIVE_BOX_NAME,
      description: 'Sized 0 or 1 by the Delphi box job daemon',
    });
  }
}

export interface NarrativeBoxUserDataSettings {
  region: string;
  imageRef?: string;
  loginSecretName: string;
  databaseHost: string;
  databasePort: string;
  databaseName: string;
  keyArn: string;
  logGroupName: string;
}

/**
 * User data. The hard cap is armed before anything that can fail, and a box
 * that cannot arm it powers off at once (cdk/buildBox.ts). Leaving the group
 * decrements it, so the group starts no replacement; if that call fails the
 * box powers off anyway (shutdown terminates) and the job daemon decides from
 * the queue whether a box is still wanted. Any failure while starting leaves
 * the group at once.
 */
export function narrativeBoxUserData(s: NarrativeBoxUserDataSettings): ec2.UserData {
  const ud = ec2.UserData.forLinux();
  const capSeconds = NARRATIVE_BOX_HARD_CAP_MINUTES * 60;
  const idleSeconds = NARRATIVE_BOX_IDLE_MINUTES * 60;
  const leave = [
    '#!/bin/bash',
    '# Takes this box out of its group (decrementing it), then powers off.',
    'set -u',
    'token=$(curl -fsS -m 5 -X PUT http://169.254.169.254/latest/api/token -H "X-aws-ec2-metadata-token-ttl-seconds: 60" || true)',
    'iid=$(curl -fsS -m 5 -H "X-aws-ec2-metadata-token: $token" http://169.254.169.254/latest/meta-data/instance-id || true)',
    '[ -n "$iid" ] && aws autoscaling terminate-instance-in-auto-scaling-group ' +
      `--region ${s.region} --instance-id "$iid" --should-decrement-desired-capacity || true`,
    'sleep 30',
    'poweroff',
  ];
  ud.addCommands(
    'set -euo pipefail',
    'exec > >(tee -a /var/log/polis-narrative-box.log) 2>&1',
    // The backstop, armed first: five minutes after the cap, whatever happens.
    `if ! shutdown -h +${NARRATIVE_BOX_HARD_CAP_MINUTES + 5} "polis narrative box hard cap"; then poweroff -f; exit 1; fi`,
    `cat << 'POLIS_NARRATIVE_LEAVE' > /usr/local/bin/polis-narrative-leave\n${leave.join('\n')}\nPOLIS_NARRATIVE_LEAVE`,
    'chmod 755 /usr/local/bin/polis-narrative-leave',
    `setsid bash -c 'sleep ${capSeconds}; /usr/local/bin/polis-narrative-leave; poweroff -f' </dev/null >/dev/null 2>&1 &`,
    // A failure anywhere below takes the box away at once.
    'trap \'rc=$?; [ "$rc" -eq 0 ] || setsid /usr/local/bin/polis-narrative-leave </dev/null >/dev/null 2>&1 &\' EXIT',
    'install -d -m 755 /run/polis-narrative/activity',
    'touch /run/polis-narrative/activity/last',
    `setsid bash -c 'while sleep 60; do ` +
      `[ $(( $(date +%s) - $(stat -c %Y /run/polis-narrative/activity/last) )) -ge ${idleSeconds} ] ` +
      `&& exec /usr/local/bin/polis-narrative-leave; done' </dev/null >/dev/null 2>&1 &`,
  );
  if (!s.imageRef) {
    ud.addCommands(
      'echo "polis narrative box: no image digest configured (narrativeBoxImageDigest); leaving the group"',
      'exit 1',
    );
    return ud;
  }
  const registry = s.imageRef.split('/')[0];
  ud.addCommands(
    'dnf install -y docker jq',
    'systemctl enable --now docker',
    'umask 077',
    'install -d -m 700 /run/polis-narrative/secrets',
    `aws secretsmanager get-secret-value --region ${s.region} --secret-id ${s.loginSecretName} ` +
      '--query SecretString --output text > /run/polis-narrative/secrets/login.json',
    'jq -er .username /run/polis-narrative/secrets/login.json > /run/polis-narrative/secrets/db-user',
    'jq -er .password /run/polis-narrative/secrets/login.json > /run/polis-narrative/secrets/db-password',
    'rm -f /run/polis-narrative/secrets/login.json',
    // The container runs as its own user; the directory stays closed to others on the host.
    'chmod 755 /run/polis-narrative/secrets',
    'chmod 444 /run/polis-narrative/secrets/db-user /run/polis-narrative/secrets/db-password',
    'umask 022',
    `aws ecr get-login-password --region ${s.region} | docker login --username AWS --password-stdin ${registry}`,
    `docker pull ${s.imageRef}`,
    'docker run -d --name polis-narrative --restart on-failure:3 --network host \\',
    '  --read-only --tmpfs /tmp:size=16m --cap-drop ALL --security-opt no-new-privileges:true --ulimit core=0 \\',
    `  --log-driver awslogs --log-opt awslogs-region=${s.region} --log-opt awslogs-group=${s.logGroupName} \\`,
    `  -e POLIS_NARRATIVE_DB_HOST=${s.databaseHost} -e POLIS_NARRATIVE_DB_PORT=${s.databasePort} \\`,
    `  -e POLIS_NARRATIVE_DB_NAME=${s.databaseName} -e POLIS_NARRATIVE_DB_SSLMODE=verify-full \\`,
    '  -e POLIS_NARRATIVE_DB_USER_FILE=/run/secrets/db-user -e POLIS_NARRATIVE_DB_PASSWORD_FILE=/run/secrets/db-password \\',
    `  -e POLIS_NARRATIVE_SEALING_KEY_ARN=${s.keyArn} \\`,
    '  -e POLIS_NARRATIVE_ACTIVITY_FILE=/run/polis-narrative/activity/last \\',
    '  -v /run/polis-narrative/secrets:/run/secrets:ro -v /run/polis-narrative/activity:/run/polis-narrative/activity \\',
    `  ${s.imageRef}`,
  );
  return ud;
}
